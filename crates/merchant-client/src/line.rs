//! The lines both canonical forms share. Every line is checked to hold no line feed, so the
//! lines of a canonical form cannot be read in two ways.

use sha2::{Digest, Sha256};

use crate::Error;

pub(crate) const MAX_METHOD: usize = 32;
pub(crate) const MAX_TARGET: usize = 8192;

/// An HTTP method, byte for byte: `GET` and `get` are two methods.
pub(crate) fn method(method: &str) -> Result<&str, Error> {
    let token = |b: u8| b.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&b);
    let fits = (1..=MAX_METHOD).contains(&method.len());
    if fits && method.bytes().all(token) {
        Ok(method)
    } else {
        Err(Error::Method)
    }
}

/// The path and the query as they were sent, with `/` for an empty path. Nothing is decoded,
/// folded, reordered or removed.
pub(crate) fn target(target: &[u8]) -> Result<Vec<u8>, Error> {
    let mut out = Vec::with_capacity(target.len() + 1);
    if matches!(target.first(), None | Some(b'?')) {
        out.push(b'/');
    }
    out.extend_from_slice(target);
    let visible = |b: &u8| b.is_ascii_graphic() && *b != b'#';
    if out[0] == b'/' && out.len() <= MAX_TARGET && out.iter().all(visible) {
        Ok(out)
    } else {
        Err(Error::Target)
    }
}

/// SHA-256 of a body, as it stands in a canonical form.
pub(crate) fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
