//! The memo that ties a payment to one invoice (`spec/v1.md` section 2.3).
//!
//! `spec/vectors/memo.json` holds the same rule for other implementations.

/// What stands before the nonce.
const PREFIX: &str = "x402:v1:nonce=";

/// The characters a nonce may have at most. This service issues 22; a client accepts up to these.
const MAX_NONCE_CHARS: usize = 64;

/// The memo that pays the invoice of `nonce`, without zero padding. `None` when it is not a nonce.
pub fn for_nonce(nonce: &str) -> Option<String> {
    is_nonce(nonce.as_bytes()).then(|| format!("{PREFIX}{nonce}"))
}

/// The nonce that a memo names, or `None` when the memo has any other form. Only the zero bytes at
/// the end, which fill the memo field, are left out of the comparison.
pub fn nonce_of(memo: &[u8]) -> Option<&str> {
    let end = memo.iter().rposition(|byte| *byte != 0)? + 1;
    let nonce = memo[..end].strip_prefix(PREFIX.as_bytes())?;
    if !is_nonce(nonce) {
        return None;
    }
    std::str::from_utf8(nonce).ok()
}

/// Whether a payment with this memo is for the invoice of `nonce`.
pub fn pays(memo: &[u8], nonce: &str) -> bool {
    nonce_of(memo) == Some(nonce)
}

fn is_nonce(text: &[u8]) -> bool {
    let allowed = |b: &u8| b.is_ascii_alphanumeric() || *b == b'-' || *b == b'_';
    (1..=MAX_NONCE_CHARS).contains(&text.len()) && text.iter().all(allowed)
}
