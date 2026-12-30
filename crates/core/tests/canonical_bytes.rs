//! The request digest and the MAC of a merchant request are built in one crate, so two programs
//! cannot disagree about the bytes (`spec/v1.md` 2.7 and 2.8).

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

const OWNER: &str = "crates/merchant-client/";

/// The crates that give SHA-256 or an HMAC by themselves.
const HASH_CRATES: [&str; 2] = ["sha2", "hmac"];

/// What a source has to name to hash with SHA-256 or to make an HMAC, in any case of letters:
/// through the two crates, or through the TLS provider that is linked already. The last three
/// are the first lines of the two canonical forms, and what the fingerprint of a key is made of. The scan finds a second implementation written
/// in the usual way; it does not stop one that is written to pass it, and review does.
const NAMES: [&str; 7] = [
    "sha256",
    "sha2::",
    "hmac",
    "aws_lc_rs::digest",
    "zenvoy-pay-request-",
    "zenvoy-pay-mac-",
    "zenvoy-pay-key-fingerprint-",
];

/// The lines that name one of them. A line that is a comment does not count; the text after
/// `//` in a line of code does, since it may stand inside a string.
fn named(source: &str) -> Vec<usize> {
    let mut found = Vec::new();
    for (at, line) in source.lines().enumerate() {
        let code = line.trim_start().to_ascii_lowercase();
        if !code.starts_with("//") && NAMES.iter().any(|name| code.contains(name)) {
            found.push(at + 1);
        }
    }
    found
}

#[test]
fn the_canonical_bytes_have_one_implementation() {
    let mut found = Vec::new();
    let mut owned = 0;
    for (path, source) in common::product_sources() {
        let lines = named(&source);
        if path.starts_with(OWNER) {
            owned += lines.len();
        } else {
            found.extend(lines.iter().map(|line| format!("{path}:{line}")));
        }
    }
    assert!(owned > 0, "the scan no longer sees the owner");
    assert!(found.is_empty(), "{found:?}");
}

#[test]
fn only_the_owner_of_the_canonical_bytes_depends_on_the_hash_crates() {
    let root = common::root();
    let mut users = Vec::new();
    for path in common::files(&root.join("crates"), &|n| n == "Cargo.toml") {
        let manifest = std::fs::read_to_string(&path).unwrap();
        for (name, _) in common::dependencies(&manifest) {
            if HASH_CRATES.contains(&name.as_str()) {
                users.push(format!("{} {name}", common::rel(&path)));
            }
        }
    }
    let owner = format!("{OWNER}Cargo.toml");
    assert_eq!(users, [format!("{owner} hmac"), format!("{owner} sha2")]);
}

#[test]
fn the_scan_sees_each_way_to_build_the_bytes() {
    let source = "\
        let a = Sha256::digest(bytes);\n\
        // Sha256 in a comment\n\
        use sha2::Digest;\n\
        let b = Hmac::<S>::new_from_slice(key)?;\n\
        let c = aws_lc_rs::digest::digest(&ALGORITHM, bytes);\n\
        const LABEL: &str = \"zenvoy-pay-request-v2\";\n\
        const OTHER: &str = \"zenvoy-pay-mac-v2\";\n\
        let d = merchant_client::digest::of(&request)?;\n\
        let e = sha3::Keccak256::digest(bytes);\n\
        let f = hashes::sha256::Hash::hash(bytes);\n\
        let g = \"https://\".len() + digest::SHA256.output_len;\n\
        let h = key(HMAC_SHA256, bytes);\n\
        const THIRD: &str = \"zenvoy-pay-key-fingerprint-v2\";\n";
    assert_eq!(named(source), [1, 3, 4, 5, 6, 7, 10, 11, 12, 13]);
    // Each name is seen by itself.
    for name in NAMES {
        assert_eq!(named(&format!("let a = 1;\nlet b = \"{name}\";\n")), [2]);
    }
}

/// A key id is checked where it is sent, where it is registered and where a stored one is given out
/// to name a file. All take the same ids because they ask the owner, and the module of the merchants
/// has no letters of its own.
#[test]
fn a_merchant_is_registered_by_the_key_id_rule_of_the_owner() {
    let path = "crates/facilitator/src/merchant.rs";
    let source = common::product_part(&common::read(path));
    assert_eq!(source.matches("merchant_client::key_id(").count(), 2);
    assert!(!source.contains("b'-'"), "{path} has a second rule");
}
