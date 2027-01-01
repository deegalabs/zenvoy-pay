//! Checks recorded evidence: what a Zcash transaction pays to a shop address, and for which nonce. The
//! payout that belongs to it is not checked yet, so nothing here says that the two belong together.
//!
//! It asks one named server, opens no wallet and no database, and stores nothing.

use std::io::Write;

use pay_core::memo;
use pay_core::params::TESTNET;
use zcash_watch::{
    read_incoming, Address, ChainSource, IncomingKey, Output, PaymentError, Place, SourceError,
    RECEIVER_BYTES, TXID_BYTES,
};

/// Why the command ended without a match. The last line of each text is for programs: `MISMATCH` with
/// a reason when something speaks against the evidence, `NOT CHECKED` with a reason when the check was
/// not completed. A line before it can say more. No text has a key or a URL in it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum Failure {
    /// Refused before any question.
    #[error("{0}\nNOT CHECKED arguments")]
    Arguments(String),
    /// Not about the evidence: this program could not do its work.
    #[error("{0}\nNOT CHECKED program")]
    Program(String),
    /// No answer, or one that cannot be true.
    #[error("{0}\nNOT CHECKED zcash-server")]
    ZcashServer(SourceError),
    /// The test network is reset now and then, and a server can drop what is old.
    #[error("NOT CHECKED zcash-transaction-not-found")]
    ZcashNotFound,
    #[error("{0}\nNOT CHECKED zcash-transaction-unreadable")]
    ZcashUnreadable(String),
    /// In no block of the main chain, or not as deep as the service waits for.
    #[error("NOT CHECKED zcash-transaction-not-confirmed")]
    ZcashNotConfirmed,
    #[error("MISMATCH no-payment-to-the-shop")]
    NoPaymentToTheShop,
    #[error("MISMATCH no-invoice-in-the-memo")]
    NoInvoiceInTheMemo,
    /// A payment was found, and the payout was not looked at.
    #[error("NOT CHECKED bsc-side")]
    BscSide,
}

impl From<SourceError> for Failure {
    fn from(error: SourceError) -> Self {
        Self::ZcashServer(error)
    }
}

impl From<PaymentError> for Failure {
    fn from(error: PaymentError) -> Self {
        Self::ZcashUnreadable(error.to_string())
    }
}

/// What a transaction pays to one shop address for one nonce.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paid {
    /// As the memo names it: letters, digits, `-` and `_`.
    pub nonce: String,
    /// All outputs for this nonce together.
    pub value_zat: u64,
}

/// Checks the Zcash half and writes one line for each nonce that the transaction pays for at this
/// address. It never ends well: a payment that is found ends with [`Failure::BscSide`].
///
/// `shop` has to come from [`IncomingKey::address`]: its receiver is compared with the outputs, and its
/// text is printed.
pub async fn check(
    server: &impl ChainSource,
    key: &IncomingKey,
    shop: &Address,
    txid: &[u8; TXID_BYTES],
    out: &mut impl Write,
) -> Result<(), Failure> {
    let found = server.transaction(txid).await?;
    let found = found.ok_or(Failure::ZcashNotFound)?;
    let tip = server.tip().await?;
    let outputs = read_incoming(key, txid, &found, tip)?;
    let height = match found.place {
        Place::Mined(height) if TESTNET.is_deep_enough(height, tip) => height,
        _ => return Err(Failure::ZcashNotConfirmed),
    };
    // A block at the tip is 1 deep.
    let deep = u64::from(tip - height) + 1;
    for Paid { nonce, value_zat } in counted(&outputs, &shop.receiver)? {
        let shop = &shop.text;
        writeln!(
            out,
            "zcash: block {height}, {deep} deep; {value_zat} zat to {shop}; nonce {nonce}"
        )
        .map_err(|e| Failure::Program(format!("standard output: {e}")))?;
    }
    Err(Failure::BscSide)
}

/// What the outputs of one transaction pay to the shop, by nonce, in the order of the transaction.
///
/// An output counts when it is made for this receiver, has a value and has a memo that names a nonce,
/// all three. The outputs for one nonce add up (`spec/v1.md`, rules V3 and V4).
pub fn counted(outputs: &[Output], shop: &[u8; RECEIVER_BYTES]) -> Result<Vec<Paid>, Failure> {
    let to_shop = |output: &&Output| output.receiver == *shop && output.value_zat > 0;
    let mut to_shop = outputs.iter().filter(to_shop).peekable();
    if to_shop.peek().is_none() {
        return Err(Failure::NoPaymentToTheShop);
    }
    let mut paid: Vec<Paid> = Vec::new();
    for output in to_shop {
        let Some(nonce) = memo::nonce_of(&output.memo[..]) else {
            continue;
        };
        match paid.iter_mut().find(|paid| paid.nonce == nonce) {
            Some(paid) => {
                let sum = paid.value_zat.checked_add(output.value_zat);
                paid.value_zat = sum.ok_or_else(|| {
                    Failure::ZcashUnreadable("the values for one nonce are too large".to_owned())
                })?;
            }
            None => paid.push(Paid {
                nonce: nonce.to_owned(),
                value_zat: output.value_zat,
            }),
        }
    }
    if paid.is_empty() {
        return Err(Failure::NoInvoiceInTheMemo);
    }
    Ok(paid)
}
