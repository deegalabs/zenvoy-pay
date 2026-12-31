//! The MAC of a request from a merchant to the facilitator (`spec/v1.md` 2.8).

use std::fmt;
use std::hint::black_box;

use hmac::block_api::HmacCore;
use hmac::digest::block_api::{Buffer, CoreProxy};
use hmac::{Hmac, KeyInit, Mac};
use sha2::Sha256;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use crate::{line, Error};

/// First line of the canonical string. A change of the string is a new label.
pub const LABEL: &str = "zenvoy-pay-mac-v1";

/// What [`fingerprint`] puts through the key. It has no line feed and every canonical string has one, so
/// it is the string of no call.
pub const FINGERPRINT_LABEL: &str = "zenvoy-pay-key-fingerprint-v1";

/// How long a key is. There is no other length.
pub const KEY_BYTES: usize = 32;
const MIN_REQUEST_ID: usize = 22;
const MAX_REQUEST_ID: usize = 64;

/// A merchant's API key as its file holds it: 32 bytes written as 64 lower-case hex characters.
/// The proxy and the facilitator decode it here alone. It prints nothing of itself, and its memory
/// is cleared on drop. Reading the file is `pay_core::secrets`' part.
///
/// A call is signed and verified under this type and under no other bytes, so what [`Key::from_hex`]
/// refuses is never a key.
pub struct Key(Box<Zeroizing<[u8; KEY_BYTES]>>);

impl Key {
    /// The key of this text, which is the whole content: no prefix, space or line feed. A key of
    /// zeros is refused: it is what a place for a key holds when nobody put one there.
    pub fn from_hex(text: &[u8]) -> Result<Self, Error> {
        let digit = |b: &u8| matches!(b, b'0'..=b'9' | b'a'..=b'f');
        if text.len() != 2 * KEY_BYTES || !text.iter().all(digit) {
            return Err(Error::KeyText);
        }
        if text.iter().all(|b| *b == b'0') {
            return Err(Error::KeyText);
        }
        // On the heap before the key is in it, so moving `Key` copies no key bytes.
        let mut key = Box::new(Zeroizing::new([0; KEY_BYTES]));
        hex::decode_to_slice(text, key.as_mut_slice()).map_err(|_| Error::KeyText)?;
        Ok(Self(key))
    }

    /// The bytes. Never log or format them.
    pub fn bytes(&self) -> &[u8] {
        self.0.as_slice()
    }
}

impl fmt::Debug for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Key([redacted])")
    }
}

/// What a merchant's request to the facilitator signs. It has no `Debug`.
#[derive(Clone, Copy)]
pub struct Call<'a> {
    pub method: &'a str,
    /// The path and the query, as sent.
    pub target: &'a [u8],
    /// Milliseconds since the Unix epoch. A header's text becomes one through [`timestamp`].
    pub timestamp_ms: u64,
    pub request_id: &'a str,
    pub body: &'a [u8],
}

/// The bytes that are signed.
pub fn canonical(call: &Call<'_>) -> Result<Vec<u8>, Error> {
    let method = line::method(call.method)?;
    let target = line::target(call.target)?;
    let timestamp = call.timestamp_ms.to_string();
    let request_id = request_id(call.request_id)?;
    let body = line::sha256_hex(call.body);
    let mut out = Vec::with_capacity(method.len() + target.len() + request_id.len() + 90);
    for line in [
        LABEL.as_bytes(),
        method.as_bytes(),
        &target,
        timestamp.as_bytes(),
        request_id.as_bytes(),
        body.as_bytes(),
    ] {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    Ok(out)
}

/// The time that this text says: a `u64` in decimal with no sign, space or leading zero, so one
/// moment has one spelling, which is the one that is signed.
pub fn timestamp(text: &str) -> Result<u64, Error> {
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    let one_spelling = text == "0" || !text.starts_with('0');
    if !digits || !one_spelling {
        return Err(Error::Timestamp);
    }
    text.parse().map_err(|_| Error::Timestamp)
}

/// 22 to 64 characters of the base64url alphabet, taken as text and never decoded. That it
/// holds 128 random bits is the sender's duty; whether it was seen before, the receiver's rule.
fn request_id(id: &str) -> Result<&str, Error> {
    let letter = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
    if (MIN_REQUEST_ID..=MAX_REQUEST_ID).contains(&id.len()) && id.bytes().all(letter) {
        Ok(id)
    } else {
        Err(Error::RequestId)
    }
}

/// The state of the hash and of the MAC is cleared on drop only with the feature `zeroize` of `sha2`.
/// Without it this does not compile. `Hmac` itself does not say that it is cleared, so what it
/// holds is asked: the state of two hashes, and the bytes that do not fill a block yet.
const _: () = {
    const fn cleared_on_drop<T: ZeroizeOnDrop>() {}
    cleared_on_drop::<Sha256>();
    cleared_on_drop::<<Sha256 as CoreProxy>::Core>();
    cleared_on_drop::<Buffer<HmacCore<Sha256>>>();
};

/// More of the stack than a MAC uses: measured, not promised by the libraries. A debug build for a
/// processor without instructions for SHA-256 needs the most, about half of this.
const STACK_OF_A_MAC: usize = 16 * 1024;

/// Makes the MAC of these bytes under the key and gives it to `end`. Nothing else puts a key into a MAC.
///
/// The library copies the key into a block on the stack and leaves it there. So all of the work is done
/// in one call below this one, and then a second call zeros a 16 KiB stack buffer. No rule of the compiler
/// says that the buffer covers what the first call used: that was measured, in a debug and a release build.
fn over<T>(key: &Key, bytes: &[u8], end: impl FnOnce(Hmac<Sha256>) -> T) -> Result<T, Error> {
    let done = below(key, bytes, end);
    clear_the_stack();
    done
}

#[inline(never)]
fn below<T>(key: &Key, bytes: &[u8], end: impl FnOnce(Hmac<Sha256>) -> T) -> Result<T, Error> {
    let mut mac = Hmac::<Sha256>::new_from_slice(key.bytes()).map_err(|_| Error::KeyText)?;
    mac.update(bytes);
    Ok(end(mac))
}

#[inline(never)]
fn clear_the_stack() {
    let mut used = [0_u8; STACK_OF_A_MAC];
    used.zeroize();
    black_box(&used);
}

/// What the facilitator remembers a key by when it has let the key go. It says whether two keys are the
/// same one, and gives nothing of the key. Never log or format it: it has no `Debug`.
#[derive(Clone, Copy)]
pub struct Fingerprint([u8; 32]);

impl Fingerprint {
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
}

/// The fingerprint of a key.
pub fn fingerprint(key: &Key) -> Result<Fingerprint, Error> {
    let bytes = FINGERPRINT_LABEL.as_bytes();
    over(key, bytes, |mac| {
        Fingerprint(mac.finalize().into_bytes().into())
    })
}

/// The MAC of a call under a merchant's key.
pub fn tag(key: &Key, call: &Call<'_>) -> Result<[u8; 32], Error> {
    over(key, &canonical(call)?, |mac| {
        mac.finalize().into_bytes().into()
    })
}

/// Whether `tag` is the MAC of the call under the key, compared in constant time. A call that
/// cannot be signed verifies nothing.
#[must_use]
pub fn verify(key: &Key, call: &Call<'_>, tag: &[u8]) -> bool {
    let is_it = |mac: Hmac<Sha256>| mac.verify_slice(tag).is_ok();
    canonical(call).is_ok_and(|bytes| over(key, &bytes, is_it).unwrap_or(false))
}
