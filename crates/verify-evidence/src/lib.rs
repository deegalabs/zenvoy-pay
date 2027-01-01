//! Checks recorded evidence: what a Zcash transaction pays to a shop address and for which nonce, and
//! whether a transaction on BSC testnet is the payout of the published contract for that nonce.
//!
//! It asks one server of each chain, opens no wallet and no database, and stores nothing. What a server
//! says about its chain is its word.

use std::fmt;
use std::io::Write;

use bsc_settle::{PaidIn, PayoutEvent, Payouts, ReadError, RpcError};
use pay_core::memo;
use pay_core::params::TESTNET;
use pay_core::settlement::PayoutTxId;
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
    /// No answer, or one that cannot be true.
    #[error("{0}\nNOT CHECKED bsc-node")]
    BscNode(RpcError),
    #[error("the BSC node is on chain {0}\nNOT CHECKED other-chain")]
    OtherChain(u64),
    #[error("NOT CHECKED bsc-transaction-not-found")]
    BscNotFound,
    #[error("NOT CHECKED bsc-transaction-not-final")]
    BscNotFinal,
    #[error("MISMATCH bsc-transaction-reverted")]
    BscReverted,
    #[error("MISMATCH no-payout-of-the-contract")]
    NoPayoutOfTheContract,
    #[error("MISMATCH other-invoice")]
    OtherInvoice,
    #[error("MISMATCH other-payee")]
    OtherPayee,
    #[error("MISMATCH contract-record-differs")]
    ContractRecordDiffers,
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

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        match error {
            ReadError::Node(error) => Self::BscNode(error),
            ReadError::WrongChain { node, .. } => Self::OtherChain(node),
            ReadError::NotFound => Self::BscNotFound,
            ReadError::NotFinal => Self::BscNotFinal,
            ReadError::Reverted => Self::BscReverted,
        }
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

/// The Zcash half: a transaction in a block, deep enough, that pays this shop address for at least one
/// nonce. Only [`payment`] makes one, and nothing changes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    height: u32,
    /// A block at the tip is 1 deep.
    deep: u64,
    /// The address, as text.
    shop: String,
    paid: Vec<Paid>,
}

impl Payment {
    /// Height of the block, and how deep it is.
    pub fn block(&self) -> (u32, u64) {
        (self.height, self.deep)
    }

    /// The address that was paid, as text.
    pub fn shop(&self) -> &str {
        &self.shop
    }

    /// One entry for each nonce, and never empty.
    pub fn paid(&self) -> &[Paid] {
        &self.paid
    }
}

/// Checks the Zcash half.
///
/// `shop` has to come from [`IncomingKey::address`]: its receiver is compared with the outputs, and its
/// text is printed.
pub async fn payment(
    server: &impl ChainSource,
    key: &IncomingKey,
    shop: &Address,
    txid: &[u8; TXID_BYTES],
) -> Result<Payment, Failure> {
    let found = server.transaction(txid).await?;
    let found = found.ok_or(Failure::ZcashNotFound)?;
    let tip = server.tip().await?;
    let outputs = read_incoming(key, txid, &found, tip)?;
    let height = match found.place {
        Place::Mined(height) if TESTNET.is_deep_enough(height, tip) => height,
        _ => return Err(Failure::ZcashNotConfirmed),
    };
    Ok(Payment {
        height,
        deep: u64::from(tip - height) + 1,
        shop: shop.text.clone(),
        paid: counted(&outputs, &shop.receiver)?,
    })
}

/// Checks that `payout` paid `payee` for an invoice that `payment` pays, and writes what it found. On
/// success the last line is `MATCH`, and only this function writes it.
///
/// A payment for two nonces matches the payout of either. The line `zcash:` then names the one that
/// was paid out. When no payout was found, there is a line for each nonce.
pub async fn check_pair(
    payment: &Payment,
    payouts: &Payouts,
    payout: PayoutTxId,
    payee: &bsc_settle::Address,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let nonces: Vec<&str> = payment.paid.iter().map(|p| p.nonce.as_str()).collect();
    let found = find(payouts, payout, &nonces).await;
    let shown = match &found {
        Ok(found) => &payment.paid[found.nonce..=found.nonce],
        Err(_) => &payment.paid[..],
    };
    let (height, deep, shop) = (payment.height, payment.deep, &payment.shop);
    for Paid { nonce, value_zat } in shown {
        write_line(
            out,
            format_args!(
                "zcash: block {height}, {deep} deep; {value_zat} zat to {shop}; nonce {nonce}"
            ),
        )?;
    }
    let found = found?;
    write_payout(payouts, &found, out)?;
    if found.event.merchant != *payee {
        return Err(Failure::OtherPayee);
    }
    recorded(payouts, &found).await?;
    write_line(out, format_args!("MATCH"))
}

/// Checks that `payout` is a payout for the invoice of `nonce`, and writes what it found. Nothing is
/// said about a Zcash payment or about who should have been paid, so on success the last line is
/// `MATCH payout-only` and never `MATCH`.
pub async fn check_payout(
    nonce: &str,
    payouts: &Payouts,
    payout: PayoutTxId,
    out: &mut impl Write,
) -> Result<(), Failure> {
    write_line(out, format_args!("zcash: not checked"))?;
    let found = find(payouts, payout, &[nonce]).await?;
    write_payout(payouts, &found, out)?;
    recorded(payouts, &found).await?;
    write_line(out, format_args!("MATCH payout-only"))
}

/// The payout of an invoice.
struct FoundPayout {
    all: PaidIn,
    event: PayoutEvent,
    /// Its place in the list of nonces that were asked for.
    nonce: usize,
}

/// The first payout of the transaction that is for one of `nonces`. The service makes one payout in a
/// transaction, so no other one is looked for.
async fn find(
    payouts: &Payouts,
    payout: PayoutTxId,
    nonces: &[&str],
) -> Result<FoundPayout, Failure> {
    let all = payouts.paid_in(payout).await?;
    if all.events.is_empty() {
        return Err(Failure::NoPayoutOfTheContract);
    }
    let keys: Vec<_> = nonces.iter().map(|n| payouts.invoice_key(n)).collect();
    let found = all.events.iter().find_map(|event| {
        let nonce = keys.iter().position(|key| *key == event.invoice_key)?;
        Some((*event, nonce))
    });
    let (event, nonce) = found.ok_or(Failure::OtherInvoice)?;
    Ok(FoundPayout { all, event, nonce })
}

/// The event alone is not enough: the contract has to hold the same payee and amount.
async fn recorded(payouts: &Payouts, found: &FoundPayout) -> Result<(), Failure> {
    if payouts.is_recorded(&found.all, &found.event).await? {
        Ok(())
    } else {
        Err(Failure::ContractRecordDiffers)
    }
}

fn write_payout(
    payouts: &Payouts,
    found: &FoundPayout,
    out: &mut impl Write,
) -> Result<(), Failure> {
    let (chain, contract, height) = (payouts.chain(), payouts.contract(), found.all.height);
    let PayoutEvent {
        merchant, amount, ..
    } = found.event;
    write_line(
        out,
        format_args!(
            "bsc: chain {chain}, contract {contract}, block {height}: {amount} units to {merchant}"
        ),
    )
}

fn write_line(out: &mut impl Write, line: fmt::Arguments<'_>) -> Result<(), Failure> {
    writeln!(out, "{line}").map_err(|e| Failure::Program(format!("standard output: {e}")))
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
