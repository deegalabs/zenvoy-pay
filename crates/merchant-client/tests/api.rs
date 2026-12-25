//! The wire types of the facilitator's API: what each side writes, what decodes, and what an
//! answer nobody knows becomes.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::collections::BTreeSet;

use merchant_client::api::{
    read, Amount, Bytes32, Challenge, Digest, Extra, InvoiceAnswer, InvoiceRequest, MemoBinding,
    Nonce, ReadAnswer, ReadInvoice, ReadRequest, Reason, Received, Txid, Unreadable, VerifyAnswer,
    VerifyRequest, INVOICES, KEY_ID, MAC, PREFIX, READ, REQUEST_ID, TIMESTAMP, VERIFY,
};
use serde_json::{json, Value};

const SPEC: &str = include_str!("../../../spec/v1.md");
const MEMO_VECTORS: &str = include_str!("../../../spec/vectors/memo.json");

/// Section 4 of the spec, and nothing after it.
fn section() -> &'static str {
    let (_, rest) = SPEC.split_once("\n## 4. API for merchants\n").unwrap();
    rest.split_once("\n## ")
        .map_or(rest, |(section, _)| section)
}

/// The first cell of every row of the section's tables that is a quoted name, the head of a
/// table aside.
fn rows() -> BTreeSet<String> {
    let lines: Vec<_> = section().lines().collect();
    let head = |at: usize| {
        lines
            .get(at + 1)
            .is_some_and(|next| next.starts_with("|---"))
    };
    lines
        .iter()
        .enumerate()
        .filter(|(at, _)| !head(*at))
        .filter_map(|(_, line)| line.strip_prefix("| `"))
        .filter_map(|rest| rest.split_once("` |"))
        .map(|(name, _)| name.to_owned())
        .collect()
}

/// The part of the section between two texts that it holds once each.
fn part(from: &str, to: &str) -> &'static str {
    let (_, rest) = section().split_once(from).unwrap();
    rest.split_once(to).unwrap().0
}

/// The names in the last cell of the row for this `result`, next to which it is written.
fn fields_of(result: &str) -> BTreeSet<String> {
    let row = part(&format!("\n| `{result}` |"), " |\n");
    let (_, cell) = row.rsplit_once(" | ").unwrap();
    let names = cell.split('`').skip(1).step_by(2);
    names.map(str::to_owned).collect()
}

/// Every key a body is written with, at any depth.
fn keys(value: &Value, into: &mut BTreeSet<String>) {
    if let Value::Object(map) = value {
        for (key, inner) in map {
            into.insert(key.clone());
            keys(inner, into);
        }
    }
}

fn txid() -> Txid {
    Txid::try_from("cd".repeat(32)).unwrap()
}

/// One answer of each kind the facilitator writes, with the bytes it is written as.
fn answers() -> Vec<(VerifyAnswer, Value)> {
    vec![
        (
            VerifyAnswer::Serve {
                txid: txid(),
                network: "zcash:testnet".to_owned(),
            },
            json!({ "result": "serve", "txid": "cd".repeat(32), "network": "zcash:testnet" }),
        ),
        (
            VerifyAnswer::NotYet {
                challenge: challenge(),
                closes_at_ms: 1_800_000_300_000,
                server_time_ms: 1_800_000_000_000,
            },
            json!({
                "result": "not-yet",
                "challenge": challenge_json(),
                "closes_at_ms": 1_800_000_300_000_u64,
                "server_time_ms": 1_800_000_000_000_u64
            }),
        ),
        (
            VerifyAnswer::AlreadyServed,
            json!({ "result": "already-served" }),
        ),
        (
            VerifyAnswer::Refused {
                reason: Reason::NoValidNonce,
            },
            json!({ "result": "refused", "reason": "no-valid-nonce" }),
        ),
    ]
}

/// What a read answers for an invoice that has only the fields every state has.
fn seen() -> ReadInvoice {
    ReadInvoice {
        state: "SEEN".to_owned(),
        challenge: challenge(),
        closes_at_ms: 1_800_000_300_000,
        server_time_ms: 1_800_000_000_000,
        payout_amount: "4000000000000000000".to_owned(),
        payout_decimals: 18,
        invoice_key: Bytes32::from([0xef; 32]),
        received: None,
        reason: None,
        payout_tx: None,
    }
}

fn seen_json() -> Value {
    json!({
        "result": "invoice",
        "state": "SEEN",
        "challenge": challenge_json(),
        "closes_at_ms": 1_800_000_300_000_u64,
        "server_time_ms": 1_800_000_000_000_u64,
        "payout_amount": "4000000000000000000",
        "payout_decimals": 18,
        "invoice_key": format!("0x{}", "ef".repeat(32))
    })
}

/// A read with every field the answer has, which no one state gives.
fn seen_in_full() -> ReadInvoice {
    ReadInvoice {
        received: Some(Received::from(0)),
        reason: Some("late".to_owned()),
        payout_tx: Some(Bytes32::from([0xcd; 32])),
        ..seen()
    }
}

fn seen_in_full_json() -> Value {
    let mut full = seen_json();
    full["received"] = json!("0");
    full["reason"] = json!("late");
    full["payout_tx"] = json!(format!("0x{}", "cd".repeat(32)));
    full
}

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
    assert_eq!(PREFIX, "Zenvoy-");
    let mut names = BTreeSet::new();
    for name in [KEY_ID, TIMESTAMP, REQUEST_ID, MAC] {
        assert!(name.starts_with(PREFIX), "{name}");
        assert!(name.len() > PREFIX.len(), "{name}");
        names.insert(name.to_owned());
    }
    for reason in Reason::ALL {
        names.insert(reason.name().to_owned());
    }
    let mut kinds = BTreeSet::new();
    for (answer, _) in answers() {
        // A kind of answer added later does not compile until it is named here, which is
        // where its line in `answers` and its row in the table are asked for.
        kinds.insert(match answer {
            VerifyAnswer::Serve { .. } => 0,
            VerifyAnswer::NotYet { .. } => 1,
            VerifyAnswer::AlreadyServed => 2,
            VerifyAnswer::Refused { .. } => 3,
            VerifyAnswer::Unknown => 4,
        });
        let value = serde_json::to_value(&answer).unwrap();
        let result = value["result"].as_str().unwrap();
        names.insert(result.to_owned());
        let fields = value.as_object().unwrap().keys();
        let fields: BTreeSet<_> = fields.filter(|key| *key != "result").cloned().collect();
        assert_eq!(fields_of(result), fields, "{result}");
    }
    // The table of the read is the list of its fields, `result` among them.
    let read_fields: BTreeSet<_> = seen_in_full_json()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    let of_read = part("`POST /v1/invoices/read` asks", "\n- Tests:");
    let listed: BTreeSet<_> = of_read
        .lines()
        .filter_map(|line| line.strip_prefix("| `")?.split_once("` |"))
        .map(|(name, _)| name.to_owned())
        .collect();
    assert_eq!(listed, read_fields);
    for name in ["nonce", r#"{"result":"none"}"#, "invoice"] {
        assert!(of_read.contains(&format!("`{name}`")), "{name}");
    }
    names.extend(read_fields);
    // The tables of the section hold these names and no other: a row nobody writes, or a
    // reason the code does not have, fails here as a missing one does.
    assert_eq!(kinds, BTreeSet::from([0, 1, 2, 3]));
    assert_eq!(rows(), names);

    for call in [INVOICES, VERIFY, READ] {
        assert!(section().contains(&format!("`POST {call}`")), "{call}");
    }
    let invoice = InvoiceRequest {
        request_digest: Digest::from([0xab; 32]),
        amount: amount("1"),
    };
    let verify = VerifyRequest {
        nonce: nonce("abc"),
        txid: Some(txid()),
        request_digest: Digest::from([0xab; 32]),
    };
    let answer = InvoiceAnswer {
        challenge: challenge(),
        closes_at_ms: 2,
        server_time_ms: 1,
    };
    let asks = "`POST /v1/verify` asks";
    let of_invoices = part("`POST /v1/invoices` asks", asks);
    for (text, body) in [
        (of_invoices, serde_json::to_value(&invoice)),
        (of_invoices, serde_json::to_value(&answer)),
        (part(asks, "\n|"), serde_json::to_value(&verify)),
    ] {
        let mut written = BTreeSet::new();
        keys(&body.unwrap(), &mut written);
        for key in written {
            assert!(text.contains(&format!("`{key}`")), "{key}");
        }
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

    let verify = VerifyRequest {
        nonce: nonce("AAECAwQFBgcICQoLDA0ODw"),
        txid: Some(txid()),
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

    for (answer, text) in answers() {
        assert_eq!(serde_json::to_value(&answer).unwrap(), text);
        assert_eq!(
            read::<VerifyAnswer>(text.to_string().as_bytes()),
            Ok(answer)
        );
    }
}

#[test]
fn a_read_is_written_as_the_spec_shows_it() {
    let request = ReadRequest {
        nonce: nonce("AAECAwQFBgcICQoLDA0ODw"),
    };
    assert_eq!(
        serde_json::to_string(&request).unwrap(),
        r#"{"nonce":"AAECAwQFBgcICQoLDA0ODw"}"#
    );
    assert_eq!(
        serde_json::to_string(&ReadAnswer::None).unwrap(),
        r#"{"result":"none"}"#
    );
    // A field that a state does not have is absent and not null.
    for (invoice, text) in [(seen(), seen_json()), (seen_in_full(), seen_in_full_json())] {
        let answer = ReadAnswer::Invoice(Box::new(invoice));
        assert_eq!(serde_json::to_value(&answer).unwrap(), text);
        assert_eq!(read::<ReadAnswer>(text.to_string().as_bytes()), Ok(answer));
    }
    let decode = |text: &Value| read::<ReadAnswer>(text.to_string().as_bytes());
    assert_eq!(decode(&json!({ "result": "none" })), Ok(ReadAnswer::None));
    assert_eq!(
        decode(&json!({ "result": "later" })),
        Ok(ReadAnswer::Unknown)
    );
    // Every field that every state has is asked for, and none of them has a second spelling.
    for field in seen_json().as_object().unwrap().keys() {
        let mut without = seen_json();
        without.as_object_mut().unwrap().remove(field);
        assert_eq!(decode(&without), Err(Unreadable), "{field}");
    }
    for (field, bad) in [
        ("invoice_key", json!("ef".repeat(32))),
        ("received", json!(0)),
        ("payout_tx", json!("cd".repeat(32))),
        ("payout_decimals", json!("18")),
    ] {
        let mut text = seen_in_full_json();
        text[field] = bad;
        assert_eq!(decode(&text), Err(Unreadable), "{field}");
    }
}

#[test]
fn a_read_that_names_a_field_twice_is_refused() {
    let decode = |text: &str| read::<ReadAnswer>(text.as_bytes());
    let full = seen_in_full_json();
    let text = full.to_string();
    let twice = |field: &str, value: &Value| {
        let rest = text.strip_prefix('{').unwrap();
        decode(&format!("{{\"{field}\":{value},{rest}"))
    };
    for (field, value) in full.as_object().unwrap() {
        assert_eq!(twice(field, value), Err(Unreadable), "{field}");
    }
    let none = r#"{"result":"none","result":"none"}"#;
    assert_eq!(decode(none), Err(Unreadable));
    // It is the second of the two that is refused, and not a field in front.
    assert!(twice("later", &json!(1)).is_ok());
}

#[test]
fn what_was_received_may_be_nothing_and_has_one_spelling() {
    for (good, value) in [("0", 0), ("1", 1), ("18446744073709551615", u64::MAX)] {
        let received = Received::from(value);
        assert_eq!(serde_json::to_value(received).unwrap(), json!(good));
        assert_eq!(Received::try_from(good.to_owned()), Ok(received));
        assert_eq!(received.zatoshis(), value);
    }
    for bad in [
        "",
        "00",
        "01",
        "+1",
        "-0",
        "0.0",
        " 0",
        "18446744073709551616",
    ] {
        assert!(Received::try_from(bad.to_owned()).is_err(), "{bad:?}");
    }
}

#[test]
fn a_key_and_a_payout_transaction_are_0x_and_64_lower_case_hex_characters() {
    let hex = "0123456789abcdef".repeat(4);
    let good = format!("0x{hex}");
    let word = Bytes32::try_from(good.clone()).unwrap();
    assert_eq!(hex::encode(word.bytes()), hex);
    assert_eq!(String::from(word), good);
    for bad in [
        String::new(),
        hex.clone(),
        format!("0X{hex}"),
        format!("0x{}", hex.to_uppercase()),
        format!("0x{}", &hex[..62]),
        format!("0x{hex}00"),
        format!("0x{}g", &hex[..63]),
        format!("0x0x{}", &hex[..62]),
    ] {
        assert!(Bytes32::try_from(bad.clone()).is_err(), "{bad:?}");
    }
}

#[test]
fn an_answer_with_an_unknown_tag_is_one_that_serves_nothing() {
    let decode = |text: &str| read::<VerifyAnswer>(text.as_bytes());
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
    // A field of an answer that this side does not know is passed over: it cannot be what
    // makes an answer serve, and it does not stop one.
    let later = decode(&format!(
        r#"{{"result":"serve","txid":"{txid}","network":"zcash:testnet","later":1}}"#
    ));
    assert!(matches!(later.unwrap(), VerifyAnswer::Serve { .. }));
    for (answer, text) in answers() {
        let mut text = text;
        text["later"] = json!({ "more": 1 });
        assert_eq!(decode(&text.to_string()), Ok(answer));
    }
    let mut invoice =
        json!({ "challenge": challenge_json(), "closes_at_ms": 2, "server_time_ms": 1 });
    invoice["later"] = json!("x");
    let read_invoice: InvoiceAnswer = read(invoice.to_string().as_bytes()).unwrap();
    assert_eq!(read_invoice.closes_at_ms, 2);
    // A field added later holds no list, or the whole answer is refused.
    let with_list =
        format!(r#"{{"result":"serve","txid":"{txid}","network":"zcash:testnet","later":[]}}"#);
    // Every field of an answer is asked for: none has a value when it is missing.
    let no_network = format!(r#"{{"result":"serve","txid":"{txid}"}}"#);
    let no_close = format!(
        r#"{{"result":"not-yet","server_time_ms":1,"challenge":{}}}"#,
        challenge_json()
    );
    let no_time = format!(
        r#"{{"result":"not-yet","closes_at_ms":2,"challenge":{}}}"#,
        challenge_json()
    );
    for text in [&no_close, &no_time] {
        let text = text.replace(r#""result":"not-yet","#, "");
        assert_eq!(read::<InvoiceAnswer>(text.as_bytes()), Err(Unreadable));
    }
    // Only a field this side knows is refused when it comes twice.
    assert_eq!(
        decode(r#"{"result":"already-served","x":1,"x":2}"#),
        Ok(VerifyAnswer::AlreadyServed)
    );
    let doubled = format!(
        r#"{{"result":"refused","result":"serve","txid":"{txid}","network":"zcash:testnet"}}"#
    );
    let listed = format!(r#"["serve","{txid}","zcash:testnet"]"#);
    for text in [
        doubled.as_str(),
        listed.as_str(),
        with_list.as_str(),
        no_network.as_str(),
        no_close.as_str(),
        no_time.as_str(),
        r#"{"result":"refused"}"#,
        r#"["already-served"]"#,
        r#"["refused","no-valid-nonce"]"#,
        r#"{"result":"serve"}"#,
        r#"{"result":"serve","txid":"a","network":"b"}"#,
        r#"{"txid":"a"}"#,
        r#"{"result":["serve"]}"#,
        "[]",
        "",
    ] {
        assert_eq!(decode(text), Err(Unreadable), "{text}");
    }
    // The answer nobody knows is read and never written.
    assert!(serde_json::to_value(VerifyAnswer::Unknown).is_err());
    assert!(serde_json::to_value(Reason::Unknown).is_err());
}

#[test]
fn a_body_holds_no_list_and_one_that_cannot_be_read_is_not_quoted() {
    let hex = "ab".repeat(32);
    let good = format!(r#" {{"nonce":"abc","txid":null,"request_digest":"{hex}"}} "#);
    let request: VerifyRequest = read(good.as_bytes()).unwrap();
    assert_eq!(request.txid, None);
    // A bracket inside a text is a character and not a list.
    let text = challenge_json()
        .to_string()
        .replace("utest1example", r#"u[\"]"#);
    assert_eq!(read::<Challenge>(text.as_bytes()).unwrap().pay_to, "u[\"]");

    let serve = |rest: &str| {
        let body = format!(
            r#"{{"result":"serve","txid":"{}",{rest}}}"#,
            "cd".repeat(32)
        );
        read::<VerifyAnswer>(body.as_bytes())
    };
    // A text ends at the first quote that is not escaped, and a list after it is still one.
    let network = |answer: Result<VerifyAnswer, Unreadable>| match answer {
        Ok(VerifyAnswer::Serve { network, .. }) => network,
        other => format!("{other:?}"),
    };
    assert_eq!(network(serve(r#""network":"\"[""#)), "\"[");
    assert_eq!(network(serve(r#""network":"\\\"[""#)), "\\\"[");
    assert_eq!(network(serve(r#""network":"n","x":"\\""#)), "n");
    for rest in [
        r#""network":"n","x":"\"","y":[1]"#,
        r#""network":"n","x":"\\","y":[1]"#,
        r#""network":"n","x":"\\\"","y":[1]"#,
        r#""network":"n","x[":"a","y":[1]"#,
    ] {
        assert_eq!(serve(rest), Err(Unreadable), "{rest}");
    }

    // A body is one document, in UTF-8, and nothing stands before or after it.
    let already = br#"{"result":"already-served"}"#;
    assert_eq!(
        read::<VerifyAnswer>(already),
        Ok(VerifyAnswer::AlreadyServed)
    );
    let around = |before: &[u8], after: &[u8]| {
        let body = [before, already.as_slice(), after].concat();
        read::<VerifyAnswer>(&body)
    };
    assert_eq!(around(b" \n", b"\r\n "), Ok(VerifyAnswer::AlreadyServed));
    assert_eq!(around(b"", already), Err(Unreadable));
    assert_eq!(around(b"", b"x"), Err(Unreadable));
    assert_eq!(around(b"", b"\0"), Err(Unreadable));
    assert_eq!(around(b"\xef\xbb\xbf", b""), Err(Unreadable));
    for bad in [&b"\xff"[..], b"\xc0\xaf", b"\xed\xa0\x80"] {
        let field = [
            &br#"{"result":"already-served","x":""#[..],
            bad,
            &br#""}"#[..],
        ]
        .concat();
        assert_eq!(read::<VerifyAnswer>(&field), Err(Unreadable), "{bad:?}");
        let invoice = [
            &br#"{"closes_at_ms":2,"server_time_ms":1,"x":""#[..],
            bad,
            &br#"","challenge":"#[..],
            challenge_json().to_string().as_bytes(),
            b"}",
        ]
        .concat();
        assert_eq!(read::<InvoiceAnswer>(&invoice), Err(Unreadable), "{bad:?}");
    }

    let positional = format!(r#"["abc",null,"{hex}"]"#);
    let challenge_as_list = format!(
        r#"{{"result":"not-yet","closes_at_ms":2,"server_time_ms":1,"challenge":{}}}"#,
        r#"["exact","zcash:testnet","ZEC","1","u",300,{"memoBinding":{"version":1,"nonce":"abc"}}]"#
    );
    assert_eq!(
        read::<VerifyRequest>(positional.as_bytes()),
        Err(Unreadable)
    );
    assert_eq!(
        read::<VerifyAnswer>(challenge_as_list.as_bytes()),
        Err(Unreadable)
    );
    assert_eq!(
        read::<InvoiceRequest>(format!(r#"["{hex}","1"]"#).as_bytes()),
        Err(Unreadable)
    );

    // What was sent is in no error: a nonce in a log names a payment.
    for body in [
        r#""SECRETNONCE""#.to_owned(),
        format!(r#"{{"nonce":"abc","request_digest":"{hex}","SECRETNONCE":1}}"#),
        format!(r#"{{"nonce":7,"request_digest":"{hex}","txid":"SECRETNONCE"}}"#),
        r#"{"nonce":"SECRET NONCE","request_digest":"SECRETNONCE"}"#.to_owned(),
    ] {
        let error = read::<VerifyRequest>(body.as_bytes()).unwrap_err();
        assert_eq!(error.to_string(), "the body is not one this API reads");
        assert!(!format!("{error:?}").contains("SECRET"), "{error:?}");
    }
}

#[test]
fn a_reason_nobody_knows_is_still_a_refusal() {
    let decode = |text: &str| read::<VerifyAnswer>(text.as_bytes()).unwrap();
    assert_eq!(
        decode(r#"{"result":"refused","reason":"a-reason-of-next-year"}"#),
        VerifyAnswer::Refused {
            reason: Reason::Unknown
        }
    );
    // A reason is a text, in one spelling.
    for text in [
        r#"{"result":"refused","reason":{"no-valid-nonce":null}}"#,
        r#"{"result":"refused","reason":{"under-review":null}}"#,
        r#"{"result":"refused","reason":{"x":null}}"#,
        r#"{"result":"refused","reason":null}"#,
        r#"{"result":"refused","reason":1}"#,
    ] {
        assert_eq!(
            read::<VerifyAnswer>(text.as_bytes()),
            Err(Unreadable),
            "{text}"
        );
    }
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
    names.sort_unstable();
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

    // The memo rule of `pay-core` reads the same vectors: the two cannot part unseen.
    let vectors: Value = serde_json::from_str(MEMO_VECTORS).unwrap();
    let accepted = vectors["accepted"].as_array().unwrap();
    let refused = vectors["refused_nonces"].as_array().unwrap();
    assert!(accepted.len() >= 5 && refused.len() >= 20);
    for vector in accepted {
        let good = vector["nonce"].as_str().unwrap();
        assert!(Nonce::try_from(good.to_owned()).is_ok(), "{good}");
    }
    for bad in refused {
        let bad = bad.as_str().unwrap();
        assert!(Nonce::try_from(bad.to_owned()).is_err(), "{bad:?}");
    }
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

    let asks = json!({ "nonce": "abc" });
    assert!(serde_json::from_value::<ReadRequest>(asks.clone()).is_ok());
    // The bounds of a nonce are asked of the body too, before any row is looked for.
    for bad in ["", &"a".repeat(65), "a b"] {
        assert!(serde_json::from_value::<ReadRequest>(json!({ "nonce": bad })).is_err());
    }

    let with = |mut body: Value, field: &str| {
        body[field] = json!("x");
        body
    };
    assert!(serde_json::from_value::<InvoiceRequest>(with(invoice, "pay_to")).is_err());
    assert!(serde_json::from_value::<VerifyRequest>(with(verify, "amount")).is_err());
    assert!(serde_json::from_value::<ReadRequest>(with(asks, "txid")).is_err());
    assert!(serde_json::from_value::<Challenge>(with(challenge_json(), "payee")).is_err());
    let mut in_extra = challenge_json();
    in_extra["extra"]["memo"] = json!("x");
    assert!(serde_json::from_value::<Challenge>(in_extra).is_err());
    let mut in_binding = challenge_json();
    in_binding["extra"]["memoBinding"]["memo"] = json!("x");
    assert!(serde_json::from_value::<Challenge>(in_binding).is_err());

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
        "{request:?} {invoice:?} {answer:?} {:?} {:?} {:?} {:?}",
        ReadRequest {
            nonce: nonce("AAECAwQFBgcICQoLDA0ODw")
        },
        ReadAnswer::Invoice(Box::new(seen_in_full())),
        VerifyAnswer::NotYet {
            challenge: challenge(),
            closes_at_ms: 2,
            server_time_ms: 1
        },
        VerifyAnswer::Serve {
            txid: txid(),
            network: "zcash:testnet".to_owned()
        }
    );
    // The address is left out too: beside an amount and a time it names a merchant's sale.
    for secret in [
        "AAECAwQFBgcICQoLDA0ODw",
        &"ab".repeat(32),
        &"cd".repeat(32),
        &"ef".repeat(32),
        "utest1example",
    ] {
        assert!(!printed.contains(secret), "{printed}");
    }
    // Each is checked by what it prints, since bytes print as numbers and not as hex.
    assert_eq!(format!("{:?}", Digest::from([0xab; 32])), "Digest(..)");
    assert_eq!(format!("{:?}", nonce("abc")), "Nonce(..)");
    assert_eq!(format!("{:?}", txid()), "Txid(..)");
    assert_eq!(format!("{:?}", Bytes32::from([0xef; 32])), "Bytes32(..)");
    assert!(printed.contains("100000"), "{printed}");
    assert!(format!("{:?}", challenge()).contains("100000"));
}
