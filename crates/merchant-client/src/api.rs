//! The wire types of the facilitator's API for merchants: header names, paths, bodies and
//! answers, as `spec/v1.md` section 4 lists them. The facilitator writes what the proxy reads
//! through these types, so a name is spelled in one place. Nothing here decides a rule: the
//! types and [`read`] only say what a well-formed body is.

use serde::de::DeserializeOwned;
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
/// `POST`: a merchant asks what the payer of a nonce may see of its invoice.
pub const READ: &str = "/v1/invoices/read";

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
    #[error("what was received is a whole number of zatoshis from 0 to 2^64 - 1, in decimal digits with no leading zero")]
    Received,
    #[error("32 bytes of the settlement chain are 0x and 64 lower-case hexadecimal characters")]
    Bytes32,
}

/// A body that is not one of this API's. The text is fixed, so what was sent is in no error:
/// the decoder's own text quotes it, and a nonce in a log names a payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the body is not one this API reads")]
pub struct Unreadable;

/// Reads a body of the API from the bytes that arrived, once. Both sides read through here,
/// and from the bytes: read through a generic JSON value first, the last of two equal fields
/// that this section names would win where here both are refused. A field that is passed over is
/// passed over as often as it comes.
///
/// No body of the API holds a list, and one that does is refused. Without that, a list of the
/// values in order would be read as the body they belong to: a second spelling of the same
/// answer, which two readers could take differently.
///
/// The whole body is UTF-8, also in a field that is passed over, which the decoder alone
/// would not look at.
pub fn read<T: DeserializeOwned>(body: &[u8]) -> Result<T, Unreadable> {
    if std::str::from_utf8(body).is_err() || holds_a_list(body) {
        return Err(Unreadable);
    }
    serde_json::from_slice(body).map_err(|_| Unreadable)
}

/// Whether a `[` stands outside every text of the body. In JSON that is where a list starts.
fn holds_a_list(body: &[u8]) -> bool {
    let (mut in_text, mut escaped) = (false, false);
    for &byte in body {
        if in_text {
            match byte {
                _ if escaped => escaped = false,
                b'\\' => escaped = true,
                b'"' => in_text = false,
                _ => {}
            }
        } else if byte == b'"' {
            in_text = true;
        } else if byte == b'[' {
            return true;
        }
    }
    false
}

fn is_hex_of_32_bytes(text: &str) -> bool {
    text.len() == HEX_OF_32_BYTES
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A whole number in its one spelling: decimal digits, no leading zero, at most 2^64 - 1.
fn whole_number(text: &str) -> Option<u64> {
    let digits = text.bytes().all(|b| b.is_ascii_digit());
    if text.is_empty() || !digits || (text.len() > 1 && text.starts_with('0')) {
        return None;
    }
    text.parse().ok()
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
        whole_number(&text).ok_or(Invalid::Amount)?.try_into()
    }
}

impl From<Amount> for String {
    fn from(amount: Amount) -> Self {
        amount.0.to_string()
    }
}

/// Zatoshis that were received, written like an [`Amount`] but for one thing: it may be `0`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Received(u64);

impl Received {
    pub const fn zatoshis(self) -> u64 {
        self.0
    }
}

impl From<u64> for Received {
    fn from(zatoshis: u64) -> Self {
        Self(zatoshis)
    }
}

impl TryFrom<String> for Received {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Self, Invalid> {
        whole_number(&text).map(Self).ok_or(Invalid::Received)
    }
}

impl From<Received> for String {
    fn from(received: Received) -> Self {
        received.0.to_string()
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

/// 32 bytes as the settlement chain writes them, an invoice key or the hash of a payout's
/// transaction: `0x` and 64 lower-case hexadecimal characters. They are not printed: each names
/// a payout.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Bytes32([u8; 32]);

impl Bytes32 {
    pub const fn bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl From<[u8; 32]> for Bytes32 {
    fn from(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }
}

impl TryFrom<String> for Bytes32 {
    type Error = Invalid;

    fn try_from(text: String) -> Result<Self, Invalid> {
        let digits = text.strip_prefix("0x").ok_or(Invalid::Bytes32)?;
        let mut bytes = [0; 32];
        if is_hex_of_32_bytes(digits) && hex::decode_to_slice(digits, &mut bytes).is_ok() {
            Ok(Self(bytes))
        } else {
            Err(Invalid::Bytes32)
        }
    }
}

impl From<Bytes32> for String {
    fn from(word: Bytes32) -> Self {
        format!("0x{}", hex::encode(word.0))
    }
}

impl std::fmt::Debug for Bytes32 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Bytes32(..)")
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
/// exactly. The address is not printed: beside an amount and a time it names a merchant's sale.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

impl std::fmt::Debug for Challenge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Challenge")
            .field("scheme", &self.scheme)
            .field("network", &self.network)
            .field("asset", &self.asset)
            .field("amount", &self.amount)
            .field("max_timeout_seconds", &self.max_timeout_seconds)
            .field("extra", &self.extra)
            .finish_non_exhaustive()
    }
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
/// and one this side does not know, serves nothing. A field of an answer that this side does
/// not know is passed over, the option inside it aside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum VerifyAnswer {
    /// Serve this request, once. The transaction is one of the invoice's own payments, never
    /// a copy of the one the request named.
    Serve {
        txid: Txid,
        network: String,
    },
    /// No payment that may be served was found. The two times are those of
    /// [`InvoiceAnswer`]: from `closes_at_ms` on, the option names the invoice and is no
    /// offer to pay. That clock refuses nothing: a payment sent after it still counts when
    /// it is mined in time.
    NotYet {
        challenge: Challenge,
        closes_at_ms: u64,
        server_time_ms: u64,
    },
    /// This nonce was answered `serve` before.
    AlreadyServed,
    Refused {
        reason: Reason,
    },
    /// Any tag this side does not know. It is read and cannot be written.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// The body of `POST /v1/invoices/read`. The nonce is in the body and never in the path, since
/// paths are written to logs.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadRequest {
    pub nonce: Nonce,
}

/// The answer to `POST /v1/invoices/read`. A field that this side does not know is passed over,
/// the option inside it aside.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "kebab-case")]
pub enum ReadAnswer {
    /// The nonce is not one of the calling merchant's invoices, or its invoice was refused after a
    /// restore of the database. Which of them it is, and whose the nonce is, if anyone's, is not told.
    None,
    Invoice(Box<ReadInvoice>),
    /// Any tag this side does not know. It is read and cannot be written.
    #[serde(other, skip_serializing)]
    Unknown,
}

/// What the holder of a nonce may see of its invoice, all of it. The names in `state` and `reason`
/// are those of `spec/vectors/states.json`; one this side does not know is carried as it came.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadInvoice {
    pub state: String,
    /// The option the invoice was issued with. It names the invoice and may be no offer to pay
    /// any more.
    pub challenge: Challenge,
    /// The two times are those of [`InvoiceAnswer`].
    pub closes_at_ms: u64,
    pub server_time_ms: u64,
    /// What the merchant is paid, in the smallest units of the settlement token, as a decimal
    /// string: it may be above what 64 bits hold. It is the text as it is stored, and nothing here
    /// checks that it is a number: whoever reads it does.
    pub payout_amount: String,
    /// How many of the digits of `payout_amount` are decimals.
    pub payout_decimals: u8,
    pub invoice_key: Bytes32,
    /// The sum of the payments that count, in UNDERPAID and UNDER_REVIEW. In UNDERPAID it can be 0,
    /// and it can reach or pass the amount before the state changes: nobody is asked for a further
    /// payment when it is not below the amount.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub received: Option<Received>,
    /// Why the invoice is under review.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The hash of the transaction that paid the merchant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payout_tx: Option<Bytes32>,
}

macro_rules! reasons {
    ($($(#[$doc:meta])* $variant:ident = $name:literal,)+) => {
        /// Why a request is refused. The list is closed; `spec/v1.md` section 4 holds it, and
        /// says for each reason whether trying again can change the answer.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(from = "String")]
        pub enum Reason {
            $($(#[$doc])* #[serde(rename = $name)] $variant,)+
            /// A reason this side does not know. It is read and cannot be written.
            #[serde(skip_serializing)]
            Unknown,
        }

        /// A reason is read from a text and from nothing else, so it has one spelling.
        impl From<String> for Reason {
            fn from(name: String) -> Self {
                match name.as_str() {
                    $($name => Self::$variant,)+
                    _ => Self::Unknown,
                }
            }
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
    /// The caller has no valid nonce for this request: the nonce is not one of this merchant's
    /// invoices, is past its lifetime, was issued for another request, or was refused after a
    /// restore of the database (rules V1, V2, V6 and F5).
    /// One answer for all of them, so that it tells nobody which of them is true. Trying again
    /// with this nonce changes nothing.
    NoValidNonce = "no-valid-nonce",
    /// A payment was found that cannot settle the invoice as it is. The payer contacts the
    /// merchant. It is not final while the nonce lives: an invoice can leave the review.
    UnderReview = "under-review",
}
