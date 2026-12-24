//! The wire types of the facilitator's API for merchants: header names, paths, bodies and
//! answers, as `spec/v1.md` section 4 lists them. The facilitator writes what the proxy reads
//! through these types, so a name is spelled in one place. Nothing here decides a rule: the
//! types only say what a well-formed body is.

use serde::{Deserialize, Serialize};

/// What the name of every header of the API starts with.
pub const PREFIX: &str = "Zenvoy-";
/// The id the merchant's key was registered under.
pub const KEY_ID: &str = "Zenvoy-Key-Id";
/// Milliseconds since the Unix epoch, in decimal: line 4 of section 2.8.
pub const TIMESTAMP: &str = "Zenvoy-Timestamp";
/// Line 5 of section 2.8.
pub const REQUEST_ID: &str = "Zenvoy-Request-Id";
/// The MAC of section 2.8 in lower-case hex.
pub const MAC: &str = "Zenvoy-Mac";

/// `POST`: a merchant asks for an invoice.
pub const INVOICES: &str = "/v1/invoices";
/// `POST`: a merchant asks whether a request may be served.
pub const VERIFY: &str = "/v1/verify";

const MAX_NONCE: usize = 64;
const HEX_OF_32_BYTES: usize = 64;

/// A value that is not written as the API writes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Invalid {
    #[error("a nonce is 1 to 64 characters of the base64url alphabet")]
    Nonce,
    #[error("an amount is a whole number of zatoshis from 1 to 2^64 - 1, in decimal digits with no leading zero")]
    Amount,
    #[error("a request digest is 64 lower-case hexadecimal characters")]
    Digest,
    #[error("a transaction id is 64 lower-case hexadecimal characters")]
    Txid,
}

fn is_hex_of_32_bytes(text: &str) -> bool {
    text.len() == HEX_OF_32_BYTES
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A nonce: 1 to 64 of `[A-Za-z0-9_-]` (section 2.2). It is not printed: it names a payment.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Nonce(String);

impl Nonce {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Nonce {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Self, Invalid> {
        let letter = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        if (1..=MAX_NONCE).contains(&text.len()) && text.bytes().all(letter) {
            Ok(Self(text))
        } else {
            Err(Invalid::Nonce)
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
        f.write_str("Nonce(..)")
    }
}

/// Zatoshis, written as a decimal string and never as a JSON number: 1 to 2^64 - 1, digits only,
/// no leading zero. How much an invoice may ask for is the facilitator's rule, not this type's.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Amount(u64);

impl Amount {
    pub const fn zatoshis(self) -> u64 {
        self.0
    }
}

impl TryFrom<u64> for Amount {
    type Error = Invalid;

    fn try_from(zatoshis: u64) -> Result<Self, Invalid> {
        if zatoshis == 0 {
            Err(Invalid::Amount)
        } else {
            Ok(Self(zatoshis))
        }
    }
}

impl TryFrom<String> for Amount {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Self, Invalid> {
        let digits = text.bytes().all(|b| b.is_ascii_digit());
        if text.is_empty() || !digits || text.starts_with('0') {
            return Err(Invalid::Amount);
        }
        text.parse().map(Self).map_err(|_| Invalid::Amount)
    }
}

impl From<Amount> for String {
    fn from(amount: Amount) -> Self {
        amount.0.to_string()
    }
}

/// The request digest of section 2.7, written as 64 lower-case hexadecimal characters. It is
/// not printed: whoever holds it can test a guessed request against it.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Digest([u8; 32]);

impl Digest {
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for Digest {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl TryFrom<String> for Digest {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Self, Invalid> {
        let mut bytes = [0; 32];
        if is_hex_of_32_bytes(&text) && hex::decode_to_slice(&text, &mut bytes).is_ok() {
            Ok(Self(bytes))
        } else {
            Err(Invalid::Digest)
        }
    }
}

impl From<Digest> for String {
    fn from(digest: Digest) -> Self {
        hex::encode(digest.0)
    }
}

impl std::fmt::Debug for Digest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Digest(..)")
    }
}

/// The id of a Zcash transaction as explorers and wallets show it: 64 lower-case hexadecimal
/// characters. It is not printed: it names a payment.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Txid(String);

impl Txid {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for Txid {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Self, Invalid> {
        if is_hex_of_32_bytes(&text) {
            Ok(Self(text))
        } else {
            Err(Invalid::Txid)
        }
    }
}

impl From<Txid> for String {
    fn from(txid: Txid) -> Self {
        txid.0
    }
}

impl std::fmt::Debug for Txid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Txid(..)")
    }
}

/// The body of `POST /v1/invoices`. The address, the nonce and the deadline are not asked: the
/// facilitator decides them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InvoiceRequest {
    pub request_digest: Digest,
    pub amount: Amount,
}

/// The answer to `POST /v1/invoices`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InvoiceAnswer {
    pub challenge: Challenge,
    /// When the pay page stops asking for the payment (section 2.4), in milliseconds since the
    /// Unix epoch, by the facilitator's clock.
    pub closes_at_ms: u64,
    /// The facilitator's clock when it answered, so the reader need not trust its own.
    pub server_time_ms: u64,
}

/// The x402 payment option of one invoice, which the proxy passes to the payer as it is. A
/// field this side does not know is refused and not dropped, since the payer echoes the option
/// exactly.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Challenge {
    pub scheme: String,
    pub network: String,
    pub asset: String,
    pub amount: Amount,
    pub pay_to: String,
    pub max_timeout_seconds: u64,
    pub extra: Extra,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Extra {
    pub memo_binding: MemoBinding,
}

/// The nonce the payer writes into the memo (section 2.3). The version is carried as it was
/// sent: the payer, not this type, refuses one it does not know.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MemoBinding {
    pub version: u8,
    pub nonce: Nonce,
}

/// The body of `POST /v1/verify`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyRequest {
    pub nonce: Nonce,
    /// The transaction the proof names, when it names one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub txid: Option<Txid>,
    /// The digest of the request that carries the proof, computed from the request that arrived
    /// (rule F2).
    pub request_digest: Digest,
}

/// The answer to `POST /v1/verify`. Only `Serve` lets a request through; every other answer,
/// and one this side does not know, serves nothing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum VerifyAnswer {
    /// Serve this request, once.
    Serve {
        txid: Txid,
        network: String,
    },
    /// The invoice is open and not paid yet, or not deep enough: the payer may try again.
    NotYet {
        challenge: Challenge,
    },
    /// This nonce was answered `serve` before.
    AlreadyServed,
    Refused {
        reason: Reason,
    },
    /// Any tag this side does not know. The facilitator never writes it.
    #[serde(other)]
    Unknown,
}

macro_rules! reasons {
    ($($(#[$doc:meta])* $variant:ident = $name:literal,)+) => {
        /// Why a request is refused for good: trying again with the same nonce changes nothing.
        /// The list is closed; `spec/v1.md` section 4 holds it.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        pub enum Reason {
            $($(#[$doc])* #[serde(rename = $name)] $variant,)+
            /// A reason this side does not know. The facilitator never writes it.
            #[serde(other, rename = "unknown")]
            Unknown,
        }

        impl Reason {
            /// Every reason the facilitator gives.
            pub const ALL: &[Self] = &[$(Self::$variant,)+];

            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                    Self::Unknown => "unknown",
                }
            }
        }
    };
}

reasons! {
    /// No invoice of this merchant has this nonce. A nonce of another merchant gets this answer
    /// too (rule F5).
    UnknownNonce = "unknown-nonce",
    /// The nonce is past its lifetime (rule V1).
    Expired = "expired",
    /// The invoice was issued for another request (rule V2).
    AnotherRequest = "another-request",
    /// A payment was found that cannot settle the invoice as it is. The payer contacts the
    /// merchant.
    UnderReview = "under-review",
}
