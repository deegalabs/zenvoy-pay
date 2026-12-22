//! The settler key: the one key on this host that can move the token float.

use std::fmt;

use pay_core::secrets::Secret;
use secp256k1::ecdsa::RecoverableSignature;
use secp256k1::{Message, PublicKey, SecretKey};
use zeroize::Zeroizing;

use crate::hash::keccak256;
use crate::types::Address;

/// Signs payouts. `Debug` prints the address only, and the bytes are cleared on drop.
///
/// Copies on the stack inside libsecp256k1 and `SecretKey` are erased as well as Rust allows; that
/// is best effort, not a guarantee.
pub struct SettlerKey {
    bytes: Zeroizing<[u8; 32]>,
    address: Address,
}

/// Why the content of a key file was refused. It never carries any part of the content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum KeyError {
    #[error("the settler key must be 64 hexadecimal digits, with or without 0x, and nothing else")]
    Format,
    #[error("the settler key is not a valid secp256k1 key")]
    Invalid,
}

pub(crate) struct Signature {
    /// 0 or 1: which of the two possible public keys signed.
    pub y_parity: u8,
    pub r: [u8; 32],
    pub s: [u8; 32],
}

impl SettlerKey {
    /// Decodes the text of a key file read by `pay_core::secrets::load`.
    pub fn from_secret(secret: &Secret) -> Result<Self, KeyError> {
        Self::from_text(secret.expose())
    }

    fn from_text(text: &[u8]) -> Result<Self, KeyError> {
        let digits = text.strip_prefix(b"0x").unwrap_or(text);
        let mut bytes = Zeroizing::new([0; 32]);
        // The error of `hex` names the offending character, so it is dropped here.
        hex::decode_to_slice(digits, bytes.as_mut_slice()).map_err(|_| KeyError::Format)?;
        let address = with_secret_key(&bytes, |key| address_of(&PublicKey::from_secret_key(key)))?
            .ok_or(KeyError::Invalid)?;
        Ok(Self { bytes, address })
    }

    /// The account this key controls.
    pub fn address(&self) -> Address {
        self.address
    }

    /// Signs a 32-byte digest. The nonce is deterministic (RFC 6979) and `s` is always the low one,
    /// which EIP-2 requires.
    pub(crate) fn sign(&self, digest: [u8; 32]) -> Result<Signature, KeyError> {
        let signed = with_secret_key(&self.bytes, |key| {
            RecoverableSignature::sign_ecdsa_recoverable(Message::from_digest(digest), key)
        })?;
        let (id, compact) = signed.serialize_compact();
        let (mut r, mut s) = ([0; 32], [0; 32]);
        r.copy_from_slice(&compact[..32]);
        s.copy_from_slice(&compact[32..]);
        // Ids 2 and 3 need an r above the curve order; Ethereum cannot express them.
        match id.to_u8() {
            y_parity @ (0 | 1) => Ok(Signature { y_parity, r, s }),
            _ => Err(KeyError::Invalid),
        }
    }
}

/// Runs `f` with the key in the library's own type, which does not clear itself on drop.
fn with_secret_key<T>(bytes: &[u8; 32], f: impl FnOnce(&SecretKey) -> T) -> Result<T, KeyError> {
    let mut key = SecretKey::from_secret_bytes(*bytes).map_err(|_| KeyError::Invalid)?;
    let out = f(&key);
    key.non_secure_erase();
    Ok(out)
}

pub(crate) fn address_of(key: &PublicKey) -> Option<Address> {
    let hash = keccak256(&key.serialize_uncompressed()[1..]);
    let mut address = [0; 20];
    address.copy_from_slice(&hash[12..]);
    Address::from_bytes(address)
}

impl fmt::Debug for SettlerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SettlerKey({}, [redacted])", self.address)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The public example key of EIP-155, 0x46 repeated. It controls nothing.
    const EXAMPLE: &str = "4646464646464646464646464646464646464646464646464646464646464646";

    #[test]
    fn the_address_of_the_example_key_is_the_one_cast_gives() {
        for text in [EXAMPLE.to_owned(), format!("0x{EXAMPLE}")] {
            let key = SettlerKey::from_text(text.as_bytes()).unwrap();
            assert_eq!(
                key.address().to_string(),
                "0x9d8A62f656a8d1615C1294fd71e9CFb3E4855A4F"
            );
        }
    }

    #[test]
    fn a_key_of_another_shape_is_refused() {
        for bad in [
            String::new(),
            EXAMPLE[1..].to_owned(),
            format!("{EXAMPLE}46"),
            format!("{EXAMPLE}\r"),
            format!("{EXAMPLE}\n"),
            format!(" {EXAMPLE}"),
            format!("0X{EXAMPLE}"),
            EXAMPLE.replace('6', "g"),
        ] {
            let error = SettlerKey::from_text(bad.as_bytes()).unwrap_err();
            assert_eq!(error, KeyError::Format, "{bad:?}");
        }
        let order = "fffffffffffffffffffffffffffffffebaaedce6af48a03bbfd25e8cd0364141";
        for bad in ["0".repeat(64), order.to_owned()] {
            let error = SettlerKey::from_text(bad.as_bytes()).unwrap_err();
            assert_eq!(error, KeyError::Invalid);
        }
    }

    /// Whether `text` holds a run of the key, as hexadecimal or as a list of byte values.
    fn shows_key(text: &str) -> bool {
        let text = text.to_lowercase().replace([' ', '\n'], "");
        text.contains("464646") || text.contains("70,70,70") || text.contains("0x46,0x46")
    }

    #[test]
    fn no_format_or_error_shows_the_key() {
        assert!(shows_key(EXAMPLE) && shows_key(&format!("{:?}", [0x46; 32])));
        let key = SettlerKey::from_text(EXAMPLE.as_bytes()).unwrap();
        for text in [format!("{key:?}"), format!("{key:#?}")] {
            assert!(text.contains("[redacted]") && !shows_key(&text), "{text}");
        }
        for bad in [&EXAMPLE[1..], &format!("{EXAMPLE}zz")] {
            let error = SettlerKey::from_text(bad.as_bytes()).unwrap_err();
            assert!(!shows_key(&format!("{error} {error:?}")));
        }
    }
}
