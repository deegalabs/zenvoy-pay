//! Issuing an invoice and finding it again by its nonce (`spec/v1.md` rules S1, S2 and S4).
//!
//! An invoice row holds everything it is later checked and paid with, written once: the heights of
//! section 2.4, the rate of section 2.6, and the payout as the settlement adapter gave it. Nothing
//! here computes a key, a height or an amount of its own.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use pay_core::invoice::State;
use pay_core::params::{ChainParams, InvoiceHeights};
use pay_core::rate::{Rate, RateError};
use pay_core::settlement::{Payout, PayoutOf, Settlement};
use rand::TryCryptoRng;
use rusqlite::{named_params, OptionalExtension, Row, TransactionBehavior};

use crate::db::{is_unique_violation, Db, DbError};
use crate::merchant::MerchantId;

/// Random bytes in a nonce: 128 bits (rule S1).
const NONCE_BYTES: usize = 16;

/// What the merchant asks an invoice for. The nonce, the address, the payee and the deployment are
/// not asked: the facilitator decides them.
#[derive(Clone, PartialEq, Eq)]
pub struct NewInvoice {
    pub merchant: MerchantId,
    /// The digest of the request the invoice pays for.
    pub request_digest: [u8; 32],
    pub amount_zat: u64,
}

/// Rule F8: the digest of the request is not printed.
impl std::fmt::Debug for NewInvoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NewInvoice")
            .field("merchant", &self.merchant)
            .field("amount_zat", &self.amount_zat)
            .finish_non_exhaustive()
    }
}

/// When an invoice is issued: the chain tip the facilitator has scanned to, and its own clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssuedAt {
    pub height: u32,
    pub now_ms: u64,
}

/// An invoice as its row holds it.
#[derive(Clone, PartialEq, Eq)]
pub struct Invoice {
    pub nonce: String,
    pub merchant: MerchantId,
    /// The merchant's address, where the payer pays.
    pub address: String,
    pub request_digest: [u8; 32],
    pub amount_zat: u64,
    pub network: String,
    pub rate: Rate,
    pub payout_amount: String,
    pub payee: String,
    pub deployment: String,
    pub nonce_hash: [u8; 32],
    pub invoice_key: [u8; 32],
    pub issued_height: u32,
    pub heights: InvoiceHeights,
    pub issued_at_ms: u64,
    pub closes_at_ms: u64,
    pub state: State,
}

/// Rule F8: the nonce, the digest of the request, the nonce hash and the invoice key are not printed.
/// Whoever reads them beside each other finds the payout of the invoice.
impl std::fmt::Debug for Invoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Invoice")
            .field("merchant", &self.merchant)
            .field("amount_zat", &self.amount_zat)
            .field("network", &self.network)
            .field("rate", &self.rate)
            .field("payout_amount", &self.payout_amount)
            .field("deployment", &self.deployment)
            .field("issued_height", &self.issued_height)
            .field("heights", &self.heights)
            .field("issued_at_ms", &self.issued_at_ms)
            .field("closes_at_ms", &self.closes_at_ms)
            .field("state", &self.state)
            .finish_non_exhaustive()
    }
}

#[derive(Debug, thiserror::Error)]
pub enum InvoiceError {
    #[error("there is no such merchant")]
    NoMerchant,
    #[error("the amount has no payout: {0}")]
    Amount(#[from] RateError),
    #[error("the amount is more than the merchant is paid for in a day")]
    AboveDailyValueCap,
    #[error("the amount is more than a merchant can be paid in a day at this rate")]
    AboveContractDay,
    #[error("the time of issue is not a time the database can hold")]
    Time,
    #[error("the settlement adapter refuses the payout: {0}")]
    Payout(String),
    #[error("the random generator failed")]
    Generator,
    #[error(
        "the generator gave a nonce that was issued before, or one with the hash or key of another"
    )]
    NonceRepeated,
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for InvoiceError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Issues an invoice of `new.merchant` and returns it as it was stored.
///
/// A nonce that exists already is an error and not a reason to draw again: 128 random bits do not
/// repeat, so a repeat says the generator is broken.
pub fn issue<S: Settlement, R: TryCryptoRng>(
    db: &mut Db,
    params: &ChainParams,
    settlement: &S,
    rng: &mut R,
    at: IssuedAt,
    new: &NewInvoice,
) -> Result<Invoice, InvoiceError> {
    let mut random = [0u8; NONCE_BYTES];
    rng.try_fill_bytes(&mut random)
        .map_err(|_| InvoiceError::Generator)?;
    let nonce = URL_SAFE_NO_PAD.encode(random);

    let rate = params.rate;
    let amount: S::Amount = params
        .payout_amount(new.amount_zat)?
        .parse()
        .map_err(|e: <S::Amount as std::str::FromStr>::Err| InvoiceError::Payout(e.to_string()))?;
    let nonce_hash = settlement.nonce_hash(&nonce);
    let invoice_key = settlement.invoice_key(&nonce_hash);
    let heights = params.invoice_heights(at.height);
    let issued_at_ms = i64::try_from(at.now_ms).map_err(|_| InvoiceError::Time)?;
    let closes_at_ms =
        i64::try_from(params.payment_closes_at_ms(at.now_ms)).map_err(|_| InvoiceError::Time)?;

    let tx = db
        .conn_mut()
        .transaction_with_behavior(TransactionBehavior::Immediate)?;
    let merchant: Option<(String, u64)> = tx
        .query_row(
            "SELECT payee, daily_value_cap_zat FROM merchant WHERE id = ?1",
            [new.merchant.0],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let (payee, daily_value_cap_zat) = merchant.ok_or(InvoiceError::NoMerchant)?;
    // The stored cap was measured at the rate of its day, so the amount is measured at today's too.
    if new.amount_zat > daily_value_cap_zat {
        return Err(InvoiceError::AboveDailyValueCap);
    }
    if !params.merchant_daily_cap_fits(new.amount_zat) {
        return Err(InvoiceError::AboveContractDay);
    }
    let payee: S::Payee = payee
        .parse()
        .map_err(|e: <S::Payee as std::str::FromStr>::Err| InvoiceError::Payout(e.to_string()))?;
    let sql =
        "INSERT INTO invoice (nonce, merchant_id, request_digest, amount_zat, network, rate, \
        payout_amount, payee, deployment, nonce_hash, invoice_key, issued_height, deadline, \
        lifetime, issued_at_ms, closes_at_ms, state) \
        VALUES (:nonce, :merchant_id, :request_digest, :amount_zat, :network, :rate, \
        :payout_amount, :payee, :deployment, :nonce_hash, :invoice_key, :issued_height, :deadline, \
        :lifetime, :issued_at_ms, :closes_at_ms, :state)";
    let inserted = tx.execute(
        sql,
        named_params! {
            ":nonce": nonce,
            ":merchant_id": new.merchant.0,
            ":request_digest": new.request_digest.as_slice(),
            // `payout_units` refused what is above all ZEC, so this fits.
            ":amount_zat": new.amount_zat as i64,
            ":network": params.zcash.caip2,
            ":rate": rate.to_string(),
            ":payout_amount": amount.to_string(),
            ":payee": payee.to_string(),
            ":deployment": settlement.deployment(),
            ":nonce_hash": nonce_hash.as_slice(),
            ":invoice_key": invoice_key.as_slice(),
            ":issued_height": at.height,
            ":deadline": heights.deadline,
            ":lifetime": heights.lifetime,
            ":issued_at_ms": issued_at_ms,
            ":closes_at_ms": closes_at_ms,
            ":state": State::Created.name(),
        },
    );
    match inserted {
        Ok(_) => {}
        Err(e) if is_unique_violation(&e) => return Err(InvoiceError::NonceRepeated),
        Err(e) => return Err(e.into()),
    }
    let stored = tx
        .query_row(SELECT_BY_NONCE, [&nonce], read)
        .optional()?
        .ok_or(DbError::Corrupt("invoice"))??;
    tx.commit()?;
    Ok(stored)
}

/// The invoice of a nonce (rule S2), in whatever state it is.
pub fn by_nonce(db: &Db, nonce: &str) -> Result<Option<Invoice>, DbError> {
    match db.conn().query_row(SELECT_BY_NONCE, [nonce], read) {
        Ok(invoice) => Ok(Some(invoice?)),
        Err(rusqlite::Error::QueryReturnedNoRows) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

impl Invoice {
    /// The payout of this invoice, from its row alone. The deployment is the one the invoice was
    /// issued under, whatever the adapter of today is.
    pub fn payout<S: Settlement>(&self) -> Result<PayoutOf<S>, DbError> {
        Ok(Payout {
            deployment: self.deployment.clone(),
            nonce_hash: self.nonce_hash,
            payee: self.payee.parse().map_err(|_| DbError::Corrupt("payee"))?,
            amount: self
                .payout_amount
                .parse()
                .map_err(|_| DbError::Corrupt("payout_amount"))?,
        })
    }
}

const SELECT_BY_NONCE: &str = "SELECT i.nonce, i.merchant_id, m.address, i.request_digest, \
    i.amount_zat, i.network, i.rate, i.payout_amount, i.payee, i.deployment, i.nonce_hash, \
    i.invoice_key, i.issued_height, i.deadline, i.lifetime, i.issued_at_ms, i.closes_at_ms, i.state \
    FROM invoice i JOIN merchant m ON m.id = i.merchant_id WHERE i.nonce = ?1";

/// The outer error is SQLite's; the inner one is a row that this program would not have written.
fn read(row: &Row<'_>) -> rusqlite::Result<Result<Invoice, DbError>> {
    let rate: String = row.get("rate")?;
    let Ok(rate) = rate.parse() else {
        return Ok(Err(DbError::Corrupt("rate")));
    };
    let state: String = row.get("state")?;
    let Some(state) = State::from_name(&state) else {
        return Ok(Err(DbError::Corrupt("state")));
    };
    Ok(Ok(Invoice {
        nonce: row.get("nonce")?,
        merchant: MerchantId(row.get("merchant_id")?),
        address: row.get("address")?,
        request_digest: row.get("request_digest")?,
        amount_zat: row.get("amount_zat")?,
        network: row.get("network")?,
        rate,
        payout_amount: row.get("payout_amount")?,
        payee: row.get("payee")?,
        deployment: row.get("deployment")?,
        nonce_hash: row.get("nonce_hash")?,
        invoice_key: row.get("invoice_key")?,
        issued_height: row.get("issued_height")?,
        heights: InvoiceHeights {
            deadline: row.get("deadline")?,
            lifetime: row.get("lifetime")?,
        },
        issued_at_ms: row.get("issued_at_ms")?,
        closes_at_ms: row.get("closes_at_ms")?,
        state,
    }))
}
