//! Viewing keys: read from a file, and the addresses they give.
//!
//! A viewing key cannot spend. It shows every payment of its account, so its text is handled like
//! a secret: it is read from a file of the service user alone, and no error or debug output of this
//! module shows it.

use std::fmt;
use std::path::Path;

use pay_core::secrets::{self, SecretError};
use zcash_keys::address::UnifiedAddress;
use zcash_keys::keys::{UnifiedAddressRequest, UnifiedFullViewingKey};
use zcash_protocol::consensus::TEST_NETWORK;

/// The length of the receiver of a shielded address of the pool payments are read from.
pub const RECEIVER_BYTES: usize = 43;

/// The unified full viewing key of one account.
#[derive(Clone)]
pub struct ViewingKey(UnifiedFullViewingKey);

impl fmt::Debug for ViewingKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ViewingKey(..)")
    }
}

/// An address of an account, and the receiver a payment to it carries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Address {
    /// The unified address, as a payer's wallet takes it.
    pub text: String,
    /// The bytes compared with the recipient of an output. Address texts are never compared.
    pub receiver: [u8; RECEIVER_BYTES],
}

/// Why a viewing key was refused. It never shows the key or a part of it.
#[derive(Debug, thiserror::Error)]
pub enum KeyError {
    #[error("the viewing key file: {0}")]
    File(#[from] SecretError),
    #[error("the viewing key file does not hold one testnet viewing key and nothing else")]
    Form,
    #[error("the viewing key cannot read the pool payments are made in")]
    Pool,
    #[error("the account has no address at this position")]
    Position,
    #[error("the text is not an address that this account gives out")]
    NotOurs,
}

/// Reads the viewing key of one account from a file that only the service user can read. The file
/// holds the key as text, with or without one line feed after it, and nothing else.
pub fn load(path: &Path) -> Result<ViewingKey, KeyError> {
    ViewingKey::from_text(secrets::load(path)?.expose())
}

impl ViewingKey {
    /// The key from its text. Any byte that is not part of the key is refused, a space or a
    /// carriage return included, and so is a text that this program would write differently.
    pub fn from_text(text: &[u8]) -> Result<Self, KeyError> {
        let text = std::str::from_utf8(text).map_err(|_| KeyError::Form)?;
        // The library's error can repeat its input.
        let key = UnifiedFullViewingKey::decode(&TEST_NETWORK, text).map_err(|_| KeyError::Form)?;
        // One text for one key: the encoding takes the same key in capital letters too.
        if key.encode(&TEST_NETWORK).ok().as_deref() != Some(text) {
            return Err(KeyError::Form);
        }
        if key.orchard().is_none() {
            return Err(KeyError::Pool);
        }
        Ok(Self(key))
    }

    /// The address of this account at `position`. It has one receiver, so every position gives an
    /// address.
    pub fn address(&self, position: u32) -> Result<Address, KeyError> {
        let address = self
            .0
            .address(position.into(), UnifiedAddressRequest::ORCHARD)
            .map_err(|_| KeyError::Position)?;
        let receiver = address.orchard().ok_or(KeyError::Pool)?;
        Ok(Address {
            text: address.encode(&TEST_NETWORK),
            receiver: receiver.to_raw_address_bytes(),
        })
    }

    /// The position whose [`address`](Self::address) is exactly `text`. An address of the account's
    /// change, one with more receivers and one of a position above `u32` are not found.
    pub fn position_of(&self, text: &str) -> Result<u32, KeyError> {
        let address = UnifiedAddress::decode(&TEST_NETWORK, text).map_err(|_| KeyError::NotOurs)?;
        let receiver = address.orchard().ok_or(KeyError::NotOurs)?;
        let incoming = self.0.to_unified_incoming_viewing_key();
        let incoming = incoming.orchard().as_ref().ok_or(KeyError::Pool)?;
        let position = incoming
            .diversifier_index(receiver)
            .and_then(|index| u32::try_from(index).ok())
            .ok_or(KeyError::NotOurs)?;
        // The whole text, not only the receiver that gave the position.
        if self.address(position)?.text != text {
            return Err(KeyError::NotOurs);
        }
        Ok(position)
    }

    /// Whether both are the same key. Neither text is given to the caller.
    pub fn is(&self, other: &Self) -> bool {
        let texts = [&self.0, &other.0].map(|key| key.encode(&TEST_NETWORK));
        matches!(texts, [Ok(one), Ok(two)] if one == two)
    }

    pub(crate) fn inner(&self) -> &UnifiedFullViewingKey {
        &self.0
    }

    pub(crate) fn from_inner(key: UnifiedFullViewingKey) -> Self {
        Self(key)
    }
}
