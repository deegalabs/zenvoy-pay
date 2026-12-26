//! The API key as its file holds it: one decoder for the proxy and the facilitator.

use merchant_client::mac::{self, Call, Key};
use merchant_client::Error;

const HEX: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

#[test]
fn a_key_is_64_lower_case_hex_characters_and_nothing_else() {
    let key = Key::from_hex(HEX.as_bytes()).unwrap();
    assert_eq!(key.bytes(), hex::decode(HEX).unwrap());
    let upper = HEX.to_uppercase();
    let mut refused = vec![
        String::new(),
        HEX[..62].to_owned(),
        format!("{HEX}00"),
        format!("{HEX}\n"),
        format!(" {}", &HEX[1..]),
        format!("0x{}", &HEX[2..]),
        upper,
        format!("{}g", &HEX[..63]),
        // What a file, or a variable, that nobody filled comes to be.
        "0".repeat(64),
    ];
    // 64 characters with one that is not a hex digit, at each place.
    refused.extend((0..64).map(|at| format!("{}+{}", &HEX[..at], &HEX[at + 1..])));
    for text in refused {
        assert_eq!(
            Key::from_hex(text.as_bytes()).err(),
            Some(Error::KeyText),
            "{text:?}"
        );
    }
}

#[test]
fn a_key_prints_nothing_of_itself() {
    let key = Key::from_hex(HEX.as_bytes()).unwrap();
    for text in [format!("{key:?}"), format!("{key:#?}")] {
        assert_eq!(text, "Key([redacted])");
    }
}

/// The key of the file is the key the MAC is made with: the first entry of `mac.json`.
#[test]
fn a_key_from_its_text_signs_as_the_vectors_say() {
    let key = Key::from_hex(HEX.as_bytes()).unwrap();
    let body = hex::decode(
        "7b22726571756573745f646967657374223a2234343666646338653534623936393232366366663433613365663032646531303134623038626631383931626439636233313138623431356237373934316334222c22616d6f756e74223a22313030303030227d",
    )
    .unwrap();
    let call = Call {
        method: "POST",
        target: b"/v1/invoices",
        timestamp_ms: 1_766_500_000_000,
        request_id: "AAECAwQFBgcICQoLDA0ODw",
        body: &body,
    };
    assert_eq!(
        hex::encode(mac::tag(&key, &call).unwrap()),
        "631b97a8bc883c8be2350de4fcd9f48e6c2ec9b7eb2fd5f778ec35267a7e9d7c"
    );
    assert_eq!(key.bytes().len(), mac::KEY_BYTES);
}

/// The value was made outside this crate. Another one would make every key that is written down as used
/// look like one that never was.
#[test]
fn a_fingerprint_says_whether_two_keys_are_the_same() {
    let of = |text: &str| {
        let key = Key::from_hex(text.as_bytes()).unwrap();
        hex::encode(mac::fingerprint(&key).unwrap().bytes())
    };
    let first = of(HEX);
    assert_eq!(
        first,
        "6eaae6d550c02a79bcde2ae4012b9eedc820553633456f5d0bdb3f92e72f0ad2"
    );
    assert_eq!(of(HEX), first);
    // One bit is another key, wherever it is.
    assert_ne!(of(&format!("1{}", &HEX[1..])), first);
    assert_ne!(of(&format!("{}e", &HEX[..63])), first);
}

#[test]
fn a_key_id_is_lower_case_letters_digits_and_dashes() {
    let longest = "k".repeat(merchant_client::MAX_KEY_ID);
    // One digit short of a key, and one letter that no key has.
    let short = "a".repeat(63);
    let near = format!("{short}g");
    for id in ["shop-1", "a", "0", "a-", &longest, &short, &near] {
        assert_eq!(merchant_client::key_id(id), Ok(id), "{id}");
    }
    let long = "k".repeat(merchant_client::MAX_KEY_ID + 1);
    // The text of a key in the place of its name.
    let pasted = "0a".repeat(mac::KEY_BYTES);
    for id in [
        "", "-shop", "Shop", "shop_1", "shop 1", "shop.1", "loja-é", &long, &pasted,
    ] {
        assert_eq!(merchant_client::key_id(id), Err(Error::KeyId), "{id}");
    }
}
