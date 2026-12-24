//! The request digest: which request an invoice was issued for (`spec/v1.md` 2.7).

use sha2::{Digest, Sha256};

use crate::{line, Error};

/// First line of the canonical bytes. A change of the bytes is a new label.
pub const LABEL: &str = "zenvoy-pay-request-v1";

const MAX_HOST: usize = 253;
const MAX_LABEL: usize = 63;

/// The body of a request, as far as the digest goes.
#[derive(Clone, Copy)]
pub enum Body<'a> {
    /// The body that was sent. An empty one is a body.
    Bytes(&'a [u8]),
    /// The merchant has set, for this route, that neither the price nor the response depends
    /// on the body. It is a setting of the route and is never chosen from the request that
    /// arrived: a route without the setting takes `Bytes`.
    NotPart,
}

/// A request as the merchant's server received it. It has no `Debug`: it holds what was bought.
#[derive(Clone, Copy)]
pub struct Request<'a> {
    pub method: &'a str,
    /// The host the request was sent to. One with a port is refused; the caller does not cut
    /// the port off, since the same name on another port is another server.
    pub host: &'a str,
    /// The path and the query, as sent.
    pub target: &'a [u8],
    pub body: Body<'a>,
}

/// The bytes that are hashed.
pub fn canonical(request: &Request<'_>) -> Result<Vec<u8>, Error> {
    let method = line::method(request.method)?;
    let host = host(request.host)?;
    let target = line::target(request.target)?;
    let body = match request.body {
        Body::NotPart => String::new(),
        Body::Bytes(bytes) => line::sha256_hex(bytes),
    };
    let mut out = Vec::with_capacity(LABEL.len() + method.len() + host.len() + target.len() + 70);
    for line in [
        LABEL.as_bytes(),
        method.as_bytes(),
        host.as_bytes(),
        &target,
        body.as_bytes(),
    ] {
        out.extend_from_slice(line);
        out.push(b'\n');
    }
    Ok(out)
}

/// A DNS name in lower case, with one trailing dot removed: `API.Example.com.` and
/// `api.example.com` are one host. A port, an address in brackets and a name outside ASCII are
/// refused; a name in another script is sent in its `xn--` form. So is a name whose last label
/// is a number, which programs read as an address. The result is the one spelling of a host.
pub fn host(host: &str) -> Result<String, Error> {
    let name = host.strip_suffix('.').unwrap_or(host);
    let last = name
        .rsplit('.')
        .next()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let digits = last.bytes().all(|b| b.is_ascii_digit());
    let hex = last
        .strip_prefix("0x")
        .is_some_and(|h| h.bytes().all(|b| b.is_ascii_hexdigit()));
    let label = |label: &str| {
        (1..=MAX_LABEL).contains(&label.len())
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    };
    if name.len() <= MAX_HOST && name.split('.').all(label) && !digits && !hex {
        Ok(name.to_ascii_lowercase())
    } else {
        Err(Error::Host)
    }
}

/// The request digest.
pub fn of(request: &Request<'_>) -> Result<[u8; 32], Error> {
    Ok(Sha256::digest(canonical(request)?).into())
}
