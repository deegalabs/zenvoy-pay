//! The wire types of the facilitator's API: header names, request bodies and answers. A copy, to be
//! dropped on rebase when the facilitator lands its own.

use serde::{Deserialize, Serialize};

/// What the name of every header of the API starts with.
pub const PREFIX: &str = "Zenvoy-";
pub const KEY_ID: &str = "Zenvoy-Key-Id";
/// Milliseconds since the Unix epoch, in decimal.
pub const TIMESTAMP: &str = "Zenvoy-Timestamp";
pub const REQUEST_ID: &str = "Zenvoy-Request-Id";
/// The MAC of section 2.8 in lower-case hex.
pub const MAC: &str = "Zenvoy-Mac";

pub const INVOICES: &str = "/v1/invoices";
pub const VERIFY: &str = "/v1/verify";

const MAX_NONCE: usize = 64;

/// A nonce: 1 to 64 of `[A-Za-z0-9_-]`. It has no `Debug` content: it names a payment.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Nonce(String);

impl TryFrom<String> for Nonce {
    type Error = &'static str;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        let letter = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if (1..=MAX_NONCE).contains(&text.len()) && text.bytes().all(letter) {
            Ok(Self(text))
        } else {
            Err("not a nonce")
        }
    }
}

impl From<Nonce> for String {
    fn from(nonce: Nonce) -> Self {
        nonce.0
    }
}

impl std::fmt::Debug for Nonce {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Nonce([redacted])")
    }
}

/// The body of `POST /v1/invoices`.
#[derive(Serialize, Deserialize)]
pub struct InvoiceRequest {
    /// The digest of section 2.7 in lower-case hex.
    pub request_digest: String,
    /// Zatoshis, as a decimal string.
    pub amount: String,
}

/// The answer to `POST /v1/invoices`.
#[derive(Serialize, Deserialize)]
pub struct InvoiceAnswer {
    pub challenge: Challenge,
    pub closes_at_ms: u64,
    pub server_time_ms: u64,
}

/// The x402 payment option of one invoice, which the proxy passes to the payer as it is. A field it
/// does not know is refused and not dropped, since the payer echoes the option exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Challenge {
    pub scheme: String,
    pub network: String,
    pub asset: String,
    /// Zatoshis, as a decimal string.
    pub amount: String,
    pub pay_to: String,
    pub max_timeout_seconds: u64,
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Extra {
    pub memo_binding: MemoBinding,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoBinding {
    pub version: u8,
    pub nonce: Nonce,
}

/// The body of `POST /v1/verify`.
#[derive(Serialize, Deserialize)]
pub struct VerifyRequest {
    pub nonce: Nonce,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txid: Option<String>,
    /// The digest of the request that carries the proof, in lower-case hex.
    pub request_digest: String,
}

/// The answer to `POST /v1/verify`. Only `Serve` lets a request through.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum VerifyAnswer {
    Serve {
        txid: String,
        network: String,
    },
    NotYet {
        challenge: Challenge,
    },
    AlreadyServed,
    Refused {
        reason: String,
    },
    /// Any tag this side does not know: nothing is served on it.
    #[serde(other)]
    Unknown,
}
