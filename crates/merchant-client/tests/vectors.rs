//! `spec/vectors/digest.json` and `spec/vectors/mac.json` give their bytes through this crate.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use hmac::{Hmac, KeyInit, Mac};
use merchant_client::digest::{self, Body, Request};
use merchant_client::mac::{self, Call, Key};
use merchant_client::Error;
use serde_json::Value;
use sha2::{Digest, Sha256};

fn vectors(name: &str) -> Value {
    let path = format!(
        "{}/../../spec/vectors/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn text<'a>(entry: &'a Value, field: &str) -> &'a str {
    entry[field].as_str().unwrap()
}

fn bytes(entry: &Value, field: &str) -> Vec<u8> {
    hex::decode(text(entry, field)).unwrap()
}

fn reason(entry: &Value) -> Error {
    match text(entry, "reason") {
        "method" => Error::Method,
        "host" => Error::Host,
        "target" => Error::Target,
        "timestamp" => Error::Timestamp,
        "request_id" => Error::RequestId,
        "key" => Error::KeyText,
        other => unreachable!("unknown reason {other}"),
    }
}

/// The canonical bytes and the digest of an entry.
fn digest_of(entry: &Value) -> Result<(Vec<u8>, [u8; 32]), Error> {
    let body = entry.get("body_hex").filter(|b| !b.is_null());
    let body = body.map(|b| hex::decode(b.as_str().unwrap()).unwrap());
    let request = Request {
        method: text(entry, "method"),
        host: text(entry, "host"),
        target: text(entry, "target").as_bytes(),
        body: body.as_deref().map_or(Body::NotPart, Body::Bytes),
    };
    let canonical = digest::canonical(&request)?;
    let digest = digest::of(&request)?;
    assert_eq!(digest.to_vec(), Sha256::digest(&canonical).to_vec());
    Ok((canonical, digest))
}

fn get<'a>(method: &'a str, host: &'a str, target: &'a [u8]) -> Request<'a> {
    Request {
        method,
        host,
        target,
        body: Body::NotPart,
    }
}

/// The lines of a canonical form, without the line feed that ends each.
fn lines(canonical: &[u8]) -> Vec<&[u8]> {
    let (last, rest) = canonical.split_last().unwrap();
    assert_eq!(*last, b'\n');
    rest.split(|b| *b == b'\n').collect()
}

const TOKEN: &[u8] = b"!#$%&'*+-.^_`|~";

#[test]
fn the_request_digest_follows_the_vectors() {
    let file = vectors("digest");
    assert_eq!(text(&file, "label"), digest::LABEL);
    let accepted = file["accepted"].as_array().unwrap();
    assert!(accepted.len() >= 48);
    let mut digests = Vec::new();
    for entry in accepted {
        let (canonical, digest) = digest_of(entry).unwrap_or_else(|e| panic!("{entry}: {e}"));
        assert_eq!(canonical, text(entry, "canonical").as_bytes(), "{entry}");
        assert_eq!(digest.to_vec(), bytes(entry, "digest_hex"), "{entry}");
        digests.push(digest);
    }
    // Which entries are one request is written in the file, and every other pair differs.
    let mut group: Vec<usize> = (0..digests.len()).collect();
    for same in file["equal"].as_array().unwrap() {
        let same: Vec<usize> = same
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i.as_u64().unwrap() as usize)
            .collect();
        assert!(same.len() > 1);
        for i in &same {
            assert_eq!(group[*i], *i, "an entry is in one list");
            group[*i] = same[0];
        }
    }
    for a in 0..digests.len() {
        for b in 0..a {
            assert_eq!(
                digests[a] == digests[b],
                group[a] == group[b],
                "entries {b} and {a}"
            );
        }
    }
}

#[test]
fn a_request_without_canonical_bytes_has_no_digest() {
    let file = vectors("digest");
    let refused = file["refused"].as_array().unwrap();
    assert!(refused.len() >= 50);
    for entry in refused {
        assert_eq!(digest_of(entry).unwrap_err(), reason(entry), "{entry}");
    }
}

#[test]
fn every_byte_of_a_target_is_kept_or_refused() {
    for byte in 0..=255u8 {
        let target = [b'/', b'a', byte, b'b'];
        let fits = (0x21..=0x7e).contains(&byte) && byte != b'#';
        let digest = digest::canonical(&get("GET", "api.example.com", &target));
        let call = Call {
            method: "GET",
            target: &target,
            timestamp_ms: 7,
            request_id: "AAECAwQFBgcICQoLDA0ODw",
            body: b"",
        };
        let mac = mac::canonical(&call);
        if fits {
            assert_eq!(lines(&digest.unwrap())[3], target, "byte {byte}");
            assert_eq!(lines(&mac.unwrap())[2], target, "byte {byte}");
        } else {
            assert_eq!(digest, Err(Error::Target), "byte {byte}");
            assert_eq!(mac, Err(Error::Target), "byte {byte}");
        }
    }
}

#[test]
fn every_character_of_a_method_is_kept_or_refused() {
    for byte in 0..=0x7fu8 {
        let method = String::from_utf8(vec![b'G', byte, b't']).unwrap();
        let fits = byte.is_ascii_alphanumeric() || TOKEN.contains(&byte);
        let digest = digest::canonical(&get(&method, "api.example.com", b"/"));
        let call = Call {
            method: &method,
            target: b"/",
            timestamp_ms: 7,
            request_id: "AAECAwQFBgcICQoLDA0ODw",
            body: b"",
        };
        let mac = mac::canonical(&call);
        if fits {
            assert_eq!(lines(&digest.unwrap())[1], method.as_bytes(), "byte {byte}");
            assert_eq!(lines(&mac.unwrap())[1], method.as_bytes(), "byte {byte}");
        } else {
            assert_eq!(digest, Err(Error::Method), "byte {byte}");
            assert_eq!(mac, Err(Error::Method), "byte {byte}");
        }
    }
    assert_eq!(TOKEN.len(), 15);
}

#[test]
fn every_character_of_a_host_is_folded_or_refused() {
    for byte in 0..=0x7fu8 {
        let host = String::from_utf8(vec![b'a', byte, b'c', b'.', b'e', b'x']).unwrap();
        let fits = byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.';
        let digest = digest::canonical(&get("GET", &host, b"/"));
        if fits {
            let folded = host.to_ascii_lowercase();
            assert_eq!(lines(&digest.unwrap())[2], folded.as_bytes(), "byte {byte}");
        } else {
            assert_eq!(digest, Err(Error::Host), "byte {byte}");
        }
    }
    // Folding is of ASCII alone: a letter that another fold would turn into ASCII is refused.
    for host in [
        "\u{212a}.example",
        "\u{ff41}.example",
        "\u{17f}.example",
        "a\u{301}.example",
    ] {
        assert_eq!(digest::canonical(&get("GET", host, b"/")), Err(Error::Host));
    }
}

#[test]
fn every_character_of_a_time_and_of_a_request_id_is_kept_or_refused() {
    for byte in 0..=0x7fu8 {
        let time = String::from_utf8(vec![b'1', byte, b'2']).unwrap();
        let id = String::from_utf8([&[byte][..], &[b'A'; 21]].concat()).unwrap();
        let call = |timestamp_ms, request_id| Call {
            method: "GET",
            target: b"/",
            timestamp_ms,
            request_id,
            body: b"",
        };
        let stamp = mac::timestamp(&time);
        if byte.is_ascii_digit() {
            let timed = mac::canonical(&call(stamp.unwrap(), "AAECAwQFBgcICQoLDA0ODw"));
            assert_eq!(lines(&timed.unwrap())[3], time.as_bytes(), "byte {byte}");
        } else {
            assert_eq!(stamp, Err(Error::Timestamp), "byte {byte}");
        }
        let named = mac::canonical(&call(7, &id));
        if byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_' {
            assert_eq!(lines(&named.unwrap())[4], id.as_bytes(), "byte {byte}");
        } else {
            assert_eq!(named, Err(Error::RequestId), "byte {byte}");
        }
    }
}

#[test]
fn a_body_is_hashed_whole() {
    let body = vec![0x61u8; (1 << 20) + 1];
    let mut changed = body.clone();
    *changed.last_mut().unwrap() ^= 1;
    let post = |body| Request {
        method: "POST",
        host: "api.example.com",
        target: b"/orders",
        body: Body::Bytes(body),
    };
    let whole = digest::of(&post(&body)).unwrap();
    let call = |body| Call {
        method: "POST",
        target: b"/v1/invoices",
        timestamp_ms: 7,
        request_id: "AAECAwQFBgcICQoLDA0ODw",
        body,
    };
    let key = Key::from_hex(&[b'9'; 64]).unwrap();
    let signed = mac::tag(&key, &call(&body)).unwrap();
    assert_ne!(digest::of(&post(&body[..1 << 20])).unwrap(), whole);
    assert!(!mac::verify(&key, &call(&body[..1 << 20]), &signed));
    assert_ne!(digest::of(&post(&changed)).unwrap(), whole);
    assert!(!mac::verify(&key, &call(&changed), &signed));
}

#[test]
fn a_body_that_is_part_of_the_request_changes_the_digest_even_when_empty() {
    let request = |body| Request {
        method: "POST",
        host: "api.example.com",
        target: b"/orders",
        body,
    };
    let without = digest::of(&request(Body::NotPart)).unwrap();
    let empty = digest::of(&request(Body::Bytes(b""))).unwrap();
    let one = digest::of(&request(Body::Bytes(b"1"))).unwrap();
    assert_ne!(without, empty);
    assert_ne!(empty, one);
    // No body line can be taken for another: a body cannot be made that gives the empty line.
    let canonical = digest::canonical(&request(Body::NotPart)).unwrap();
    assert!(canonical.ends_with(b"/orders\n\n"));
}

/// HMAC-SHA256 of the lines of an entry as they are, with none of the rules of section 2.8.
fn unchecked_mac(entry: &Value) -> Vec<u8> {
    let mut mac = Hmac::<Sha256>::new_from_slice(&bytes(entry, "key_hex")).unwrap();
    let target = text(entry, "target").as_bytes();
    let target = match target.first() {
        None | Some(b'?') => [b"/", target].concat(),
        Some(_) => target.to_vec(),
    };
    let body = hex::encode(Sha256::digest(bytes(entry, "body_hex")));
    for line in [
        mac::LABEL.as_bytes(),
        text(entry, "method").as_bytes(),
        &target,
        text(entry, "timestamp_ms").as_bytes(),
        text(entry, "request_id").as_bytes(),
        body.as_bytes(),
    ] {
        mac.update(line);
        mac.update(b"\n");
    }
    mac.finalize().into_bytes().to_vec()
}

/// The key and the call of an entry, as a server reads them from a file and from headers.
fn call_of<'a>(entry: &'a Value, body: &'a [u8]) -> Result<(Key, Call<'a>), Error> {
    let key = Key::from_hex(text(entry, "key_hex").as_bytes())?;
    let call = Call {
        method: text(entry, "method"),
        target: text(entry, "target").as_bytes(),
        timestamp_ms: mac::timestamp(text(entry, "timestamp_ms"))?,
        request_id: text(entry, "request_id"),
        body,
    };
    Ok((key, call))
}

#[test]
fn the_mac_of_a_merchant_request_follows_the_vectors() {
    let file = vectors("mac");
    let accepted = file["accepted"].as_array().unwrap();
    assert_eq!(text(&file, "label"), mac::LABEL);
    assert!(accepted.len() >= 22);
    for entry in accepted {
        let body = bytes(entry, "body_hex");
        let (key, call) = call_of(entry, &body).unwrap();
        let expected = bytes(entry, "mac_hex");
        assert_eq!(
            mac::canonical(&call).unwrap(),
            text(entry, "canonical").as_bytes(),
            "{entry}"
        );
        assert_eq!(mac::tag(&key, &call).unwrap().to_vec(), expected, "{entry}");
        assert!(mac::verify(&key, &call, &expected), "{entry}");
        assert_eq!(unchecked_mac(entry), expected, "{entry}");
        assert!(!mac::verify(&key, &call, &[0; 32]), "{entry}");
    }
}

#[test]
fn a_mac_verifies_only_for_its_own_key_and_call() {
    let file = vectors("mac");
    let accepted = file["accepted"].as_array().unwrap();
    for (a, entry) in accepted.iter().enumerate() {
        let body = bytes(entry, "body_hex");
        let (key, call) = call_of(entry, &body).unwrap();
        // No entry's MAC stands for another entry: each differs in the key or in one field.
        for (b, other) in accepted.iter().enumerate() {
            assert_eq!(
                mac::verify(&key, &call, &bytes(other, "mac_hex")),
                a == b,
                "{a} and {b}"
            );
        }
        let good = bytes(entry, "mac_hex");
        for bit in 0..good.len() * 8 {
            let mut bad = good.clone();
            bad[bit / 8] ^= 1 << (bit % 8);
            assert!(!mac::verify(&key, &call, &bad), "bit {bit} of entry {a}");
        }
        // A part of a MAC, or a MAC with more after it, is not the MAC.
        for cut in 0..good.len() {
            assert!(
                !mac::verify(&key, &call, &good[..cut]),
                "the first {cut} bytes of entry {a}"
            );
        }
        let longer = [good.as_slice(), &[0]].concat();
        assert!(!mac::verify(&key, &call, &longer));
        assert!(!mac::verify(&key, &call, hex::encode(&good).as_bytes()));
    }
}

#[test]
fn a_call_that_cannot_be_signed_has_no_mac_and_verifies_nothing() {
    let file = vectors("mac");
    let refused = file["refused"].as_array().unwrap();
    assert!(refused.len() >= 34);
    let any = bytes(&file["accepted"][0], "mac_hex");
    for entry in refused {
        let body = bytes(entry, "body_hex");
        let (key, call) = match call_of(entry, &body) {
            Ok(read) => read,
            // There is no such key or no such time, so nothing to sign with or to sign.
            Err(error) => {
                assert_eq!(error, reason(entry), "{entry}");
                continue;
            }
        };
        assert_eq!(mac::tag(&key, &call).unwrap_err(), reason(entry), "{entry}");
        assert_eq!(mac::canonical(&call).unwrap_err(), reason(entry), "{entry}");
        assert!(!mac::verify(&key, &call, &any), "{entry}");
        // The MAC that a signer without these rules would make for the call is not accepted:
        // `verify` refuses the call itself and does not only fail to match.
        assert!(!mac::verify(&key, &call, &unchecked_mac(entry)), "{entry}");
    }
}

/// So no call can be made whose MAC is the fingerprint of the key.
#[test]
fn the_label_of_a_fingerprint_is_no_canonical_string() {
    let label = mac::FINGERPRINT_LABEL;
    assert!(!label.contains('\n') && !label.is_empty());
    for entry in vectors("mac")["accepted"].as_array().unwrap() {
        let body = bytes(entry, "body_hex");
        let (key, call) = call_of(entry, &body).unwrap();
        let signed = mac::canonical(&call).unwrap();
        assert!(signed.ends_with(b"\n"));
        assert_ne!(
            mac::fingerprint(&key).unwrap().bytes(),
            mac::tag(&key, &call).unwrap()
        );
    }
}

#[test]
fn a_key_has_32_bytes_and_no_other_length() {
    for len in [0, 1, 16, 31, 32, 33, 64, 65, 1000] {
        let key = Key::from_hex(hex::encode(vec![7u8; len]).as_bytes());
        assert_eq!(key.is_ok(), len == mac::KEY_BYTES, "a key of {len} bytes");
    }
}

#[test]
fn a_mac_is_compared_by_the_library_in_constant_time() {
    // No test can time the comparison, so the source is read: the tag meets the expected MAC
    // in `verify_slice` alone, and nothing in the file compares bytes with `==`.
    let source = include_str!("../src/mac.rs");
    assert_eq!(source.matches("verify_slice(tag)").count(), 1);
    for line in source.lines().filter(|l| !l.trim_start().starts_with("//")) {
        assert!(
            !line.contains("tag ==") && !line.contains("== tag"),
            "{line}"
        );
        assert!(!line.contains("verify_truncated"), "{line}");
    }
}

#[test]
fn a_mac_verifies_for_one_spelling_of_the_call_only() {
    // A reader that tidied the call before checking it would accept these under the MAC of the
    // call they resemble. Each is refused: nothing is trimmed, cut, padded or decoded.
    let file = vectors("mac");
    let entry = &file["accepted"][0];
    let body = bytes(entry, "body_hex");
    let (key, call) = call_of(entry, &body).unwrap();
    let tag = mac::tag(&key, &call).unwrap();
    assert!(mac::verify(&key, &call, &tag));
    let time = call.timestamp_ms;
    for time in [
        format!("0{time}"),
        format!(" {time}"),
        format!("{time} "),
        format!("+{time}"),
    ] {
        assert_eq!(mac::timestamp(&time), Err(Error::Timestamp), "{time:?}");
    }
    let id = call.request_id;
    for id in [
        format!("{id}="),
        format!("{id}\n"),
        format!("{id} "),
        format!(" {id}"),
    ] {
        let other = Call {
            request_id: &id,
            ..call
        };
        assert!(!mac::verify(&key, &other, &tag), "id {id:?}");
    }
    for end in [&b"#x"[..], b" ", b"\t", b"\r\n"] {
        let target = [call.target, end].concat();
        let other = Call {
            target: &target,
            ..call
        };
        assert!(!mac::verify(&key, &other, &tag), "target end {end:?}");
    }
    let spaced = Call {
        target: b"/a%20b",
        ..call
    };
    assert_eq!(lines(&mac::canonical(&spaced).unwrap())[2], b"/a%20b");
}

#[test]
fn a_last_label_is_a_number_only_when_all_of_it_is() {
    for host in ["a.0xg", "a.3com", "a.x0", "a.0x1g", "a.1-2", "0x7f.example"] {
        assert!(digest::canonical(&get("GET", host, b"/")).is_ok(), "{host}");
    }
    for host in [
        "a.0x100000000",
        "a.0x",
        "a.0X1f",
        "a.0",
        "a.00000000000000000000001",
    ] {
        assert_eq!(
            digest::canonical(&get("GET", host, b"/")),
            Err(Error::Host),
            "{host}"
        );
    }
}
