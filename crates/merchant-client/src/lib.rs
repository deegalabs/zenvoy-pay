//! The request digest and the canonical bytes of an authenticated merchant request.
//!
//! The proxy, the command line and the facilitator are to use this crate, so the bytes are
//! built in one place: `spec/v1.md` sections 2.7 and 2.8. A port to another language must
//! pass `spec/vectors/digest.json` and `spec/vectors/mac.json`. Nothing here reads a file, a
//! clock or the network.

pub mod digest;
mod line;
pub mod mac;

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
    #[error("the key is shorter than 32 bytes")]
    Key,
}
