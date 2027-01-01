//! A viewing key is read from a private file in one exact form and is never shown.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use orchard::keys::Scope;
use pay_core::secrets::SecretError;
use support::{incoming, incoming_text, key, key_text, put};
use zcash_keys::address::UnifiedAddress;
use zcash_keys::keys::{UnifiedAddressRequest, UnifiedFullViewingKey, UnifiedSpendingKey};
use zcash_protocol::consensus::{MAIN_NETWORK, TEST_NETWORK};
use zcash_watch::{load_incoming_key, load_viewing_key, IncomingKey, KeyError, ViewingKey};

fn file(bytes: &[u8], mode: u32) -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("shop.ufvk");
    put(&path, bytes, mode);
    (tmp, path)
}

#[test]
fn a_key_file_holds_the_key_with_or_without_one_line_feed() {
    let text = key_text(1);
    for written in [text.clone(), format!("{text}\n")] {
        let (_tmp, path) = file(written.as_bytes(), 0o600);
        let loaded = load_viewing_key(&path).unwrap();
        assert_eq!(loaded.address(0).unwrap(), key(1).address(0).unwrap());
    }
}

#[test]
fn a_key_file_that_others_can_read_is_refused() {
    let text = key_text(1);
    for mode in [0o640, 0o604, 0o644, 0o660] {
        let (_tmp, path) = file(text.as_bytes(), mode);
        assert!(
            matches!(
                load_viewing_key(&path),
                Err(KeyError::File(SecretError::Mode(found))) if found == mode
            ),
            "{mode:o}"
        );
    }
    let (_tmp, path) = file(text.as_bytes(), 0o400);
    assert!(load_viewing_key(&path).is_ok());
}

/// Nothing but the key: no carriage return, no space, no second line, no other case.
#[test]
fn any_byte_beside_the_key_is_refused() {
    let text = key_text(1);
    let mut other_case = text.clone().into_bytes();
    other_case[12] = other_case[12].to_ascii_uppercase();
    let mut cut = text.clone();
    cut.pop();
    let forms: Vec<Vec<u8>> = vec![
        format!("{text}\r\n").into_bytes(),
        format!("{text}\n\n").into_bytes(),
        format!(" {text}").into_bytes(),
        format!("{text} ").into_bytes(),
        format!("{text}\t\n").into_bytes(),
        format!("\n{text}").into_bytes(),
        format!("{text}\n{text}").into_bytes(),
        format!("{text}\0").into_bytes(),
        text.to_uppercase().into_bytes(),
        other_case,
        cut.into_bytes(),
        b"uviewtest1".to_vec(),
        b"\r\n".to_vec(),
        b" \n".to_vec(),
        b"\t".to_vec(),
        "uviewtest1\u{e9}".as_bytes().to_vec(),
    ];
    for form in forms {
        let (_tmp, path) = file(&form, 0o600);
        assert!(
            matches!(load_viewing_key(&path), Err(KeyError::Form)),
            "{:?}",
            String::from_utf8_lossy(&form)
        );
        assert!(matches!(ViewingKey::from_text(&form), Err(KeyError::Form)));
    }
    for empty in [&b""[..], b"\n"] {
        let (_tmp, path) = file(empty, 0o600);
        assert!(matches!(
            load_viewing_key(&path),
            Err(KeyError::File(SecretError::Empty))
        ));
    }
    assert!(matches!(ViewingKey::from_text(b""), Err(KeyError::Form)));
}

#[test]
fn a_key_of_the_main_network_is_refused() {
    let spending =
        UnifiedSpendingKey::from_seed(&MAIN_NETWORK, &[1; 32], zip32::AccountId::ZERO).unwrap();
    let main = spending
        .to_unified_full_viewing_key()
        .encode(&MAIN_NETWORK)
        .unwrap();
    assert!(matches!(
        ViewingKey::from_text(main.as_bytes()),
        Err(KeyError::Form)
    ));
}

/// A key that reads the older pools only is a key, and not one of an account that can be paid.
#[test]
fn a_key_without_the_pool_payments_are_made_in_is_refused() {
    use zcash_address::unified::{Encoding, Fvk, Revision, Ufvk, Uitem};

    let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, &key_text(1)).unwrap();
    let older = Fvk::Sapling(full.sapling().unwrap().to_bytes());
    let text = Ufvk::try_from_items(Revision::R0, vec![Uitem::Data(older)])
        .unwrap()
        .encode(&zcash_protocol::consensus::NetworkType::Test);
    assert!(matches!(
        ViewingKey::from_text(text.as_bytes()),
        Err(KeyError::Pool)
    ));
}

/// Neither the key nor an error about a text close to it shows the text.
#[test]
fn a_key_and_its_errors_do_not_show_the_key() {
    let text = key_text(1);
    let shown = format!("{:?}", key(1));
    assert_eq!(shown, "ViewingKey(..)");

    let mut damaged = text.clone().into_bytes();
    let last = damaged.len() - 1;
    damaged[last] = if damaged[last] == b'q' { b'p' } else { b'q' };
    let error = ViewingKey::from_text(&damaged).unwrap_err();
    let shown = format!("{error} {error:?}");
    for part in [&text[..24], &text[text.len() - 24..], &text[40..64]] {
        assert!(!shown.contains(part), "{shown}");
    }
    let (_tmp, path) = file(format!("{text}\r\n").as_bytes(), 0o600);
    let error = load_viewing_key(&path).unwrap_err();
    let shown = format!("{error} {error:?}");
    assert!(!shown.contains(&text[..24]), "{shown}");
}

/// The address of a position is the one the key's own derivation gives, whether or not the older
/// shielded pool has an address at that position.
#[test]
fn every_position_gives_the_address_of_that_position() {
    let text = key_text(1);
    let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, &text).unwrap();
    let (with, without) = support::positions_with_and_without_an_older_address(1);
    let key = key(1);
    let mut receivers = Vec::new();
    for position in [with, without] {
        let address = key.address(position).unwrap();
        let derived = full
            .orchard()
            .unwrap()
            .address_at(position, Scope::External);
        assert_eq!(address.receiver, derived.to_raw_address_bytes());
        assert!(address.text.starts_with("utest1"), "{}", address.text);
        receivers.push(address.receiver);
    }
    assert_ne!(receivers[0], receivers[1]);
    assert_ne!(key.address(0).unwrap(), support::key(2).address(0).unwrap());
}

/// The position is that of the whole text: no other address with the same receiver has it.
#[test]
fn a_position_is_found_only_for_an_address_the_account_gives_out() {
    let key = key(1);
    for position in [0, 1, 7, 65_536, u32::MAX] {
        let address = key.address(position).unwrap();
        assert_eq!(key.position_of(&address.text).unwrap(), position);
    }

    let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, &key_text(1)).unwrap();
    let pool = full.orchard().unwrap();
    let text = |address| {
        UnifiedAddress::from_receivers(Some(address), None, None, None, None)
            .unwrap()
            .encode(&TEST_NETWORK)
    };
    let (both, _) = support::positions_with_and_without_an_older_address(1);
    let more = full.address(both.into(), UnifiedAddressRequest::AllAvailableKeys);
    let ours = key.address(7).unwrap().text;
    let mut changed = ours.clone().into_bytes();
    let last = changed.len() - 1;
    changed[last] = if changed[last] == b'q' { b'p' } else { b'q' };
    let above = u64::from(u32::MAX) + 1;
    let others = [
        (
            "the change of the account",
            text(pool.address_at(7u32, Scope::Internal)),
        ),
        (
            "a position above u32",
            text(pool.address_at(above, Scope::External)),
        ),
        ("another key", support::key(2).address(7).unwrap().text),
        ("more receivers", more.unwrap().encode(&TEST_NETWORK)),
        (
            "the main network",
            UnifiedAddress::from_receivers(
                Some(pool.address_at(7u32, Scope::External)),
                None,
                None,
                None,
                None,
            )
            .unwrap()
            .encode(&MAIN_NETWORK),
        ),
        ("a changed character", String::from_utf8(changed).unwrap()),
        ("capital letters", ours.to_uppercase()),
        ("a space", format!("{ours} ")),
        ("a viewing key", key_text(1)),
        ("nothing", String::new()),
    ];
    for (what, text) in others {
        assert!(
            matches!(key.position_of(&text), Err(KeyError::NotOurs)),
            "{what}"
        );
    }
}

/// What a shop is given has one receiver and the first form of the encoding, and the text is the one
/// that a decoder writes back.
#[test]
fn an_address_has_one_receiver_and_the_first_revision() {
    use zcash_address::unified::{self, Container, Encoding, Receiver, Uitem};

    for position in [0, 1, u32::MAX] {
        let address = key(1).address(position).unwrap();
        let (network, revision, decoded) = unified::Address::decode(&address.text).unwrap();
        assert_eq!(revision, unified::Revision::R0);
        let items = decoded.items_as_parsed();
        assert!(
            matches!(items, [Uitem::Data(Receiver::Orchard(bytes))] if bytes == &address.receiver)
        );
        assert_eq!(decoded.encode(&network), address.text);
    }
}

/// A published file is one that everybody can read.
#[test]
fn an_incoming_key_is_read_from_a_file_of_any_mode() {
    let text = incoming_text(1);
    assert!(text.starts_with("uivktest1"));
    for (written, mode) in [
        (text.clone(), 0o600),
        (format!("{text}\n"), 0o644),
        (text.clone(), 0o444),
    ] {
        let (_tmp, path) = file(written.as_bytes(), mode);
        let loaded = load_incoming_key(&path).unwrap();
        assert_eq!(loaded.address(0).unwrap(), key(1).address(0).unwrap());
    }
    let (_tmp, path) = file(b"", 0o644);
    assert!(matches!(
        load_incoming_key(&path),
        Err(KeyError::File(SecretError::Empty))
    ));
}

#[test]
fn a_text_that_is_not_one_incoming_key_of_this_network_is_refused() {
    let text = incoming_text(1);
    let spending =
        UnifiedSpendingKey::from_seed(&MAIN_NETWORK, &[1; 32], zip32::AccountId::ZERO).unwrap();
    let main = spending
        .to_unified_full_viewing_key()
        .to_unified_incoming_viewing_key();
    let mut damaged = text.clone().into_bytes();
    let last = damaged.len() - 1;
    damaged[last] = if damaged[last] == b'q' { b'p' } else { b'q' };
    let forms: [Vec<u8>; 9] = [
        Vec::new(),
        format!("{text}\r\n").into_bytes(),
        format!(" {text}").into_bytes(),
        format!("{text}\n{text}").into_bytes(),
        text.to_uppercase().into_bytes(),
        main.encode(&MAIN_NETWORK).unwrap().into_bytes(),
        key(1).address(0).unwrap().text.into_bytes(),
        damaged,
        "uivktest1\u{e9}".as_bytes().to_vec(),
    ];
    for form in forms {
        let error = IncomingKey::from_text(&form).unwrap_err();
        assert!(matches!(error, KeyError::IncomingForm), "{form:?}");
        let shown = format!("{error} {error:?}");
        assert!(!shown.contains("uivk"), "{shown}");
    }
    assert_eq!(format!("{:?}", incoming(1)), "IncomingKey(..)");
}

/// The one mistake that would show what the account sends, so it has an error of its own.
#[test]
fn a_full_viewing_key_is_refused_by_name_as_an_incoming_one() {
    let error = IncomingKey::from_text(key_text(1).as_bytes()).unwrap_err();
    assert!(matches!(error, KeyError::Full));
    let shown = error.to_string();
    assert!(shown.contains("never publish it"), "{shown}");
    assert!(!shown.contains("uview"), "{shown}");
    // And the other way round.
    assert!(matches!(
        ViewingKey::from_text(incoming_text(1).as_bytes()),
        Err(KeyError::Form)
    ));
}

#[test]
fn an_incoming_key_without_the_pool_payments_are_made_in_is_refused() {
    use zcash_address::unified::{Encoding, Ivk, Revision, Uitem, Uivk};

    let full = UnifiedFullViewingKey::decode(&TEST_NETWORK, &key_text(1)).unwrap();
    let older = full.to_unified_incoming_viewing_key();
    let older = Ivk::Sapling(older.sapling().as_ref().unwrap().to_bytes());
    let text = Uivk::try_from_items(Revision::R0, vec![Uitem::Data(older)])
        .unwrap()
        .encode(&zcash_protocol::consensus::NetworkType::Test);
    assert!(matches!(
        IncomingKey::from_text(text.as_bytes()),
        Err(KeyError::Pool)
    ));
}

/// Both keys of an account give the same addresses and find the same positions.
#[test]
fn an_incoming_key_gives_the_addresses_of_its_full_key() {
    let (full, incoming) = (key(1), incoming(1));
    for position in [0, 1, 7, 65_536, u32::MAX] {
        let address = incoming.address(position).unwrap();
        assert_eq!(address, full.address(position).unwrap());
        assert_eq!(incoming.position_of(&address.text).unwrap(), position);
    }
    let ours = full.address(7).unwrap().text;
    for other in [key(2).address(7).unwrap().text, ours.to_uppercase()] {
        assert!(matches!(
            incoming.position_of(&other),
            Err(KeyError::NotOurs)
        ));
    }
}
