//! The request digest, the canonical bytes of an authenticated merchant request, and the wire types
//! of the facilitator's API.
//!
//! The proxy, the command line and the facilitator are to use this crate, so the bytes are
//! built in one place: `spec/v1.md` sections 2.7 and 2.8. A port to another language must
//! pass `spec/vectors/digest.json` and `spec/vectors/mac.json`. Nothing here reads a file, a
//! clock or the network.

pub mod api;
pub mod digest;
mod line;
pub mod mac;

/// The longest key id.
pub const MAX_KEY_ID: usize = 64;

/// The id a merchant's key is known by: 1 to 64 of lower-case letters, digits and `-`, not
/// starting with `-`, and not 64 hexadecimal digits, which is a key pasted in the place of its
/// name. The facilitator registers it and the proxy sends it; both check it here.
pub fn key_id(id: &str) -> Result<&str, Error> {
    let letter = |b: u8| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-';
    let bytes = id.as_bytes();
    if (1..=MAX_KEY_ID).contains(&bytes.len())
        && bytes.first() != Some(&b'-')
        && bytes.iter().all(|b| letter(*b))
        && !(bytes.len() == 2 * mac::KEY_BYTES && bytes.iter().all(u8::is_ascii_hexdigit))
    {
        Ok(id)
    } else {
        Err(Error::KeyId)
    }
}

/// The part of a request that cannot be put into canonical bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("the method is not an HTTP token of 1 to 32 bytes")]
    Method,
    #[error("the host is not a DNS name without a port")]
    Host,
    #[error("the target is not a path with an optional query of visible ASCII")]
    Target,
    #[error("the timestamp is not a whole number of milliseconds in decimal")]
    Timestamp,
    #[error("the request id is not 22 to 64 characters of the base64url alphabet")]
    RequestId,
    #[error("the key is not 64 lower-case hexadecimal characters, or all of them are 0")]
    KeyText,
    #[error(
        "the key id is not 1 to 64 of lower-case letters, digits and '-', or starts with '-', or is 64 hexadecimal digits"
    )]
    KeyId,
}
