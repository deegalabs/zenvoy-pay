//! Issuing an invoice, finding it again by its nonce (`spec/v1.md` rules S1, S2 and S4), and moving it
//! by what was read of its payments (section 3).
//!
//! An invoice row holds everything it is later checked and paid with, written once: the heights of
//! section 2.4, the rate of section 2.6, and the payout as the settlement adapter gave it. Nothing
//! here computes a key, a height or an amount of its own.

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use pay_core::invoice::{Paid, Place, ReviewReason, State, View};
use pay_core::params::{ChainParams, InvoiceHeights};
use pay_core::rate::{Rate, RateError};
use pay_core::settlement::{Payout, PayoutOf, Settlement};
use rand::TryCryptoRng;
use rusqlite::{named_params, params, Connection, OptionalExtension, Row, Transaction};

use zcash_watch::{
    read_payment, AccountKeys, ChainSource, Found, PaymentError, SourceError, ViewingKey,
    WalletError, TXID_BYTES,
};

use crate::db::{is_unique_violation, Db, DbError, NOT_REFUSED};
use crate::merchant::MerchantId;
use crate::verify::{
    check_payment, mined_height, CheckError, Checked, Output, Payment, Reading, ReadingNumber,
    Report, ReportReason, Scan, Terms,
};
use crate::watch::agrees;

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
    #[error("the merchant has as many open invoices as it may have")]
    OpenCap,
    #[error("the merchant was issued as many invoices in the last day as it may have")]
    DailyCountCap,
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
    db.write(|tx| issue_in(tx, params, settlement, rng, at, new))
}

/// [`issue`] for a caller that writes more in the same transaction. `tx` holds the write lock
/// ([`Db::write`]), so between the counts of the invoices and the new row nobody adds one.
pub(crate) fn issue_in<S: Settlement, R: TryCryptoRng>(
    tx: &Transaction<'_>,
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

    let merchant: Option<(String, u64, u32, u32)> = tx
        .query_row(
            "SELECT payee, daily_value_cap_zat, open_cap, daily_count_cap FROM merchant \
            WHERE id = ?1",
            [new.merchant.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let (payee, daily_value_cap_zat, open_cap, daily_count_cap) =
        merchant.ok_or(InvoiceError::NoMerchant)?;
    // The stored cap was measured at the rate of its day, so the amount is measured at today's too.
    if new.amount_zat > daily_value_cap_zat {
        return Err(InvoiceError::AboveDailyValueCap);
    }
    if !params.merchant_daily_cap_fits(new.amount_zat) {
        return Err(InvoiceError::AboveContractDay);
    }
    if open_invoices(tx, new.merchant, &heights)? >= open_cap as usize {
        return Err(InvoiceError::OpenCap);
    }
    if issued_since(tx, new.merchant, issued_at_ms - DAY_MS)? >= daily_count_cap {
        return Err(InvoiceError::DailyCountCap);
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
        .query_row(SELECT_BY_NONCE, [&nonce], from_row)
        .optional()?
        .ok_or(DbError::Corrupt("invoice"))??;
    Ok(stored)
}

/// How many invoices of the merchant count for its open cap ([`State::counts_for_cap`]). `new` are
/// the heights of the one that is asked for.
fn open_invoices(
    tx: &Transaction<'_>,
    merchant: MerchantId,
    new: &InvoiceHeights,
) -> Result<usize, DbError> {
    let decided: Option<u32> =
        tx.query_row("SELECT decided_height FROM scan", [], |row| row.get(0))?;
    let sql = "SELECT deadline, lifetime FROM invoice WHERE merchant_id = ?1 AND state = ?2";
    let mut statement = tx.prepare(sql)?;
    let mut open = 0;
    // While nothing is decided every state that can count does. The others are not read: a merchant
    // comes to have many invoices that are over.
    let can_count = |state: &&State| state.counts_for_cap(new, None);
    for state in State::ALL.iter().filter(can_count) {
        let of_state = params![merchant.0, state.name()];
        let heights = statement.query_map(of_state, |row| {
            Ok(InvoiceHeights {
                deadline: row.get(0)?,
                lifetime: row.get(1)?,
            })
        })?;
        for heights in heights {
            open += usize::from(state.counts_for_cap(&heights?, decided));
        }
    }
    Ok(open)
}

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// How many invoices of the merchant were issued after `after_ms`, in whatever state they are. One
/// from a time that is still to come counts: a clock that was set back opens no second day.
fn issued_since(tx: &Transaction<'_>, merchant: MerchantId, after_ms: i64) -> Result<u32, DbError> {
    let sql = "SELECT count(*) FROM invoice WHERE merchant_id = ?1 AND issued_at_ms > ?2";
    Ok(tx.query_row(sql, params![merchant.0, after_ms], |row| row.get(0))?)
}

/// The invoices of one merchant from a time that is still to come.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IssuedLater {
    /// The number of the row of the merchant.
    pub merchant_row: i64,
    pub invoices: i64,
    /// When the last of them was issued.
    pub latest_ms: i64,
}

/// The merchants with invoices that were issued after `now_ms`, in whatever state those are. Until a day
/// after the time of each, it counts in [`issued_since`].
pub(crate) fn issued_after(tx: &Transaction<'_>, now_ms: i64) -> Result<Vec<IssuedLater>, DbError> {
    let sql = "SELECT merchant_id, count(*), max(issued_at_ms) FROM invoice \
        WHERE issued_at_ms > ?1 GROUP BY merchant_id ORDER BY merchant_id";
    let mut statement = tx.prepare(sql)?;
    let rows = statement.query_map([now_ms], |row| {
        Ok(IssuedLater {
            merchant_row: row.get(0)?,
            invoices: row.get(1)?,
            latest_ms: row.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The invoice of a nonce (rule S2), in whatever state it is.
pub fn by_nonce(db: &Db, nonce: &str) -> Result<Option<Invoice>, DbError> {
    find(db.conn(), nonce)
}

/// [`by_nonce`] for a caller that is in a transaction.
pub(crate) fn find(conn: &Connection, nonce: &str) -> Result<Option<Invoice>, DbError> {
    one(conn.query_row(SELECT_BY_NONCE, [nonce], from_row))
}

/// What a query for one invoice gave. A value that a column of it cannot hold is a row that this
/// program would not have written.
fn one<T>(found: rusqlite::Result<Result<T, DbError>>) -> Result<Option<T>, DbError> {
    use rusqlite::Error::{FromSqlConversionFailure, IntegralValueOutOfRange, InvalidColumnType};

    match found.optional() {
        Ok(found) => found.transpose(),
        Err(FromSqlConversionFailure(..) | IntegralValueOutOfRange(..) | InvalidColumnType(..)) => {
            Err(DbError::Corrupt("invoice"))
        }
        Err(error) => Err(error.into()),
    }
}

/// What the holder of a nonce may see of its invoice, all of it (rule F8). What is not here is shown
/// to no payer: the transactions, the digest of the request, the payee, the rate and the heights.
///
/// It has no `Debug`: the nonce and the key name the payout.
pub(crate) struct PayerView {
    pub state: State,
    /// With `network`, `address` and `amount_zat`, the offer the invoice was issued with.
    pub nonce: String,
    pub network: String,
    pub address: String,
    pub amount_zat: u64,
    pub closes_at_ms: u64,
    pub payout_amount: String,
    pub invoice_key: [u8; 32],
    /// The sum of the payments that count, in UNDERPAID and UNDER_REVIEW. In UNDERPAID it can be 0,
    /// and it can reach or pass the amount before the state changes.
    pub received_zat: Option<u64>,
    pub reason: Option<ReviewReason>,
}

/// An invoice that could not be read.
pub(crate) struct Unread {
    /// Its row, once that was found. It names the invoice to an operator and to nobody else.
    pub row: Option<i64>,
    pub error: DbError,
}

/// The invoice of `nonce` as its payer may see it, when it is one of `merchant`, the one whose key
/// signed the call (rule F8). An invoice of another merchant is not found, whatever is in its row, and
/// neither is one that was refused after a restore of the database.
///
/// It reads what is stored and nothing else, at any time: a receipt outlives the nonce.
pub(crate) fn read(
    tx: &Transaction<'_>,
    params: &ChainParams,
    merchant: MerchantId,
    nonce: &str,
) -> Result<Option<PayerView>, Unread> {
    let mut row = None;
    view(tx, params, merchant, nonce, &mut row).map_err(|error| Unread { row, error })
}

/// [`read`], which also says in `found_row` which row it found, whatever fails after that.
fn view(
    tx: &Transaction<'_>,
    params: &ChainParams,
    merchant: MerchantId,
    nonce: &str,
    found_row: &mut Option<i64>,
) -> Result<Option<PayerView>, DbError> {
    let sql = format!("{SELECT_BY_NONCE} AND i.merchant_id = ?2 AND {NOT_REFUSED}");
    let found = tx.query_row(&sql, params![nonce, merchant.row_id()], |row| {
        let id: i64 = row.get("id")?;
        *found_row = Some(id);
        Ok(from_row(row)?.map(|invoice| (id, invoice)))
    });
    let Some((id, invoice)) = one(found)? else {
        return Ok(None);
    };
    let (received_zat, reason) = match invoice.state {
        State::Underpaid => (Some(received(tx, params, &invoice)?), None),
        State::UnderReview => {
            let sql = "SELECT received_zat FROM review WHERE invoice_id = ?1";
            let received_zat = tx.query_row(sql, [id], |row| row.get(0));
            let received_zat: Option<u64> = received_zat.optional()?;
            let received_zat = received_zat.ok_or(DbError::Corrupt("review"))?;
            (Some(received_zat), Some(stored_reason(tx, id)?))
        }
        _ => (None, None),
    };
    Ok(Some(PayerView {
        state: invoice.state,
        nonce: invoice.nonce,
        network: invoice.network,
        address: invoice.address,
        amount_zat: invoice.amount_zat,
        closes_at_ms: invoice.closes_at_ms,
        payout_amount: invoice.payout_amount,
        invoice_key: invoice.invoice_key,
        received_zat,
        reason,
    }))
}

/// The sum of the payments that count, of an UNDERPAID invoice. That state says that the scan has not
/// passed E, so the check is one that closes nothing. The scan can be past E while the state does not
/// say so, for as long as the payments of the invoice cannot be read.
fn received(tx: &Transaction<'_>, params: &ChainParams, invoice: &Invoice) -> Result<u64, DbError> {
    match check(tx, params, invoice, false, ReadingNumber::FIRST, &[]) {
        Ok((_, _, checked)) => Ok(checked.decision.received_zat),
        Err(ApplyError::Db(error)) => Err(error),
        Err(ApplyError::Check(_) | ApplyError::NoInvoice) => Err(DbError::Corrupt("payment")),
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

const SELECT_BY_NONCE: &str = "SELECT i.id, i.nonce, i.merchant_id, m.address, i.request_digest, \
    i.amount_zat, i.network, i.rate, i.payout_amount, i.payee, i.deployment, i.nonce_hash, \
    i.invoice_key, i.issued_height, i.deadline, i.lifetime, i.issued_at_ms, i.closes_at_ms, i.state \
    FROM invoice i JOIN merchant m ON m.id = i.merchant_id WHERE i.nonce = ?1";

/// The outer error is SQLite's; the inner one is a row that this program would not have written.
fn from_row(row: &Row<'_>) -> rusqlite::Result<Result<Invoice, DbError>> {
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

/// What the readings made of an invoice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Applied {
    pub state: State,
    /// Whether the payment is enough to serve the request now. Not whether it was served before.
    pub may_serve: bool,
    /// The payment to name when it is served: the first that was stored of those that are enough.
    pub served_by: Option<[u8; TXID_BYTES]>,
    /// For the operator. They are not stored here.
    pub reports: Vec<Report>,
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("no invoice has this nonce")]
    NoInvoice,
    #[error(transparent)]
    Check(#[from] CheckError),
    #[error(transparent)]
    Db(#[from] DbError),
}

impl From<rusqlite::Error> for ApplyError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Gives a reading its number. Taken before the source is asked, so that an answer that was asked for
/// earlier never replaces a later one. The count is in the database and goes on after a restart.
pub fn begin_reading(db: &Db) -> Result<ReadingNumber, DbError> {
    next_reading(db.conn())
}

/// [`begin_reading`] for a caller that is in a transaction.
pub(crate) fn next_reading(conn: &Connection) -> Result<ReadingNumber, DbError> {
    let sql = "UPDATE scan SET last_reading = last_reading + 1 RETURNING last_reading";
    let number = conn.query_row(sql, [], |row| row.get(0))?;
    Ok(ReadingNumber(number))
}

#[derive(Debug, thiserror::Error)]
pub enum ReadError {
    #[error(transparent)]
    Source(#[from] SourceError),
    /// The answer is not the transaction that was asked for. Nothing of it is used.
    #[error(transparent)]
    Bytes(#[from] PaymentError),
    #[error("the wallet has no viewing key of the merchant's account")]
    NoKey,
    #[error(transparent)]
    Wallet(#[from] WalletError),
}

/// Asks `source` for the transaction `txid` and reads what it pays to `account`, the one in the row
/// of the invoice's merchant. The key is that account's and no other.
///
/// It takes no database: `number` is from [`begin_reading`], and what is read counts for nothing
/// before [`apply`]. `tip` is the chain tip that was reported last.
pub async fn read_transaction<S: ChainSource, K: AccountKeys>(
    source: &S,
    keys: &K,
    account: u32,
    txid: &[u8; TXID_BYTES],
    number: ReadingNumber,
    tip: u32,
) -> Result<Reading, ReadError> {
    let key = keys.viewing_key(account)?.ok_or(ReadError::NoKey)?;
    let found = source.transaction(txid).await?;
    Ok(reading_of(&key, txid, found.as_ref(), number, tip)?.0)
}

/// Where an answer places the transaction that was asked for.
pub(crate) fn place_in(found: Option<&Found>) -> Place {
    match found.map(|found| found.place) {
        Some(zcash_watch::Place::Mined(height)) => Place::Mined(height),
        Some(zcash_watch::Place::Mempool) => Place::Mempool,
        Some(zcash_watch::Place::NotOnChain) => Place::NotOnChain,
        None => Place::Gone,
    }
}

/// What an answer says to the account of `key`, and how many outputs to it are in pools that no
/// payment is made in.
pub(crate) fn reading_of(
    key: &ViewingKey,
    txid: &[u8; TXID_BYTES],
    found: Option<&Found>,
    number: ReadingNumber,
    tip: u32,
) -> Result<(Reading, usize), PaymentError> {
    let mut reading = Reading {
        number,
        txid: *txid,
        place: place_in(found),
        outputs: Vec::new(),
    };
    let Some(found) = found else {
        return Ok((reading, 0));
    };
    let payment = read_payment(key, txid, found, tip)?;
    let outputs = payment.outputs.into_iter().map(|output| Output {
        action: output.index,
        receiver: output.receiver,
        value_zat: output.value_zat,
        memo: output.memo,
    });
    reading.outputs = outputs.collect();
    Ok((reading, payment.elsewhere))
}

/// Puts `readings` into the payments of the invoice of `nonce` and moves the invoice by what they say.
/// Without a reading it moves by what is stored and by how far the chain was read.
///
/// The one way in which a payment reaches an invoice. The rows are read here, under the write lock of
/// `tx` ([`Db::write`]), so what another connection wrote before is seen. A transaction of the chain
/// that pays several invoices is applied to all of them in one `tx`.
///
/// `covered` says whether the wallet scans the merchant's account from the height of issue on. When
/// it does not, no block counts as read for this invoice: a payment can be in one that never will be,
/// so the invoice is not closed.
///
/// `since` is the number of a reading that the caller began before it read any payment. An invoice
/// becomes `SEEN` or `CONFIRMED`, and may be served, only by payments that were read since then. When
/// it needs an earlier reading for that, the readings are stored and the state stays: the caller
/// reads the other payments and applies them.
pub fn apply(
    tx: &Transaction<'_>,
    params: &ChainParams,
    nonce: &str,
    covered: bool,
    since: ReadingNumber,
    readings: &[Reading],
) -> Result<Applied, ApplyError> {
    judge(tx, params, nonce, covered, since, readings, Moves::All)
}

/// [`apply`] for a caller that asked the wallet for the account at another time than the scan was
/// stored. That scan can be of another wallet, so nothing is closed by it: from CREATED to EXPIRED only
/// the watcher moves an invoice.
pub(crate) fn apply_open(
    tx: &Transaction<'_>,
    params: &ChainParams,
    nonce: &str,
    covered: bool,
    since: ReadingNumber,
    readings: &[Reading],
) -> Result<Applied, ApplyError> {
    judge(tx, params, nonce, covered, since, readings, Moves::Open)
}

/// [`apply`] for a caller that could not read every payment of the invoice. The readings there are get
/// stored, and the one move is from CONFIRMED to SEEN: when the payments read since `since` are not
/// deep and enough without the others.
pub fn step_back(
    tx: &Transaction<'_>,
    params: &ChainParams,
    nonce: &str,
    since: ReadingNumber,
    readings: &[Reading],
) -> Result<Applied, ApplyError> {
    // Without an account that is covered nothing is closed.
    judge(tx, params, nonce, false, since, readings, Moves::Back)
}

/// [`step_back`] for a step, which knows whether the account is `covered`. When the scan passed the
/// lifetime of the invoice, and each payment that could not be read was missed twice since its last reading,
/// it also closes an invoice in which no payment was found, or brings an open one to a review for what was
/// read of its payments last. For a covered account every payment on the wallet's list up to
/// `decided_height` was applied, so one that is in time there is among them.
pub(crate) fn step_back_or_close(
    tx: &Transaction<'_>,
    params: &ChainParams,
    nonce: &str,
    covered: bool,
    since: ReadingNumber,
    readings: &[Reading],
) -> Result<Applied, ApplyError> {
    judge(tx, params, nonce, covered, since, readings, Moves::Back)
}

/// Takes every CONFIRMED invoice back whose payments, as they are stored, are not deep at the heights
/// in `scan` or not where the wallet's list has them. The one who writes these calls it in the same `tx`.
pub(crate) fn step_back_all(tx: &Transaction<'_>, params: &ChainParams) -> Result<(), DbError> {
    let mut statement = tx.prepare("SELECT nonce FROM invoice WHERE state = ?1")?;
    let nonces = statement.query_map([State::Confirmed.name()], |row| row.get(0))?;
    let nonces: Vec<String> = nonces.collect::<Result<_, _>>()?;
    for nonce in nonces {
        match step_back(tx, params, &nonce, ReadingNumber::FIRST, &[]) {
            // What a check refuses is told when the payments are read.
            Ok(_) | Err(ApplyError::Check(_)) => {}
            Err(ApplyError::Db(error)) => return Err(error),
            Err(ApplyError::NoInvoice) => return Err(DbError::Corrupt("invoice")),
        }
    }
    Ok(())
}

/// Which moves the readings are enough for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Moves {
    All,
    /// All but from CREATED to EXPIRED.
    Open,
    /// From CONFIRMED to SEEN, and after the lifetime from an open state to EXPIRED or UNDER_REVIEW.
    Back,
}

fn judge(
    tx: &Transaction<'_>,
    params: &ChainParams,
    nonce: &str,
    covered: bool,
    since: ReadingNumber,
    readings: &[Reading],
    moves: Moves,
) -> Result<Applied, ApplyError> {
    let invoice = find(tx, nonce)?.ok_or(ApplyError::NoInvoice)?;
    let (id, scan, checked) = check(tx, params, &invoice, covered, since, readings)?;
    for payment in &checked.payments {
        if readings.iter().any(|reading| reading.txid == payment.txid) {
            store_payment(tx, id, payment)?;
        }
    }
    transition(tx, id, &invoice, &scan, checked, since, moves)
}

/// What the stored payments of an invoice and these readings say together, with the id of its row and
/// the scan they were checked against. It writes nothing.
fn check(
    tx: &Transaction<'_>,
    params: &ChainParams,
    invoice: &Invoice,
    covered: bool,
    since: ReadingNumber,
    readings: &[Reading],
) -> Result<(i64, Scan, Checked), ApplyError> {
    let (id, receiver) = id_and_receiver(tx, invoice)?;
    let scan = stored_scan(tx)?;
    let scan = Scan {
        decided: scan.decided.filter(|_| covered),
        ..scan
    };
    let last_reason = match invoice.state {
        State::UnderReview => Some(stored_reason(tx, id)?),
        _ => None,
    };
    let stored = marked_payments(tx, id)?;
    let answers = Answers {
        scan: &scan,
        since,
        readings,
    };
    let checked = check_answers(params, invoice, &receiver, last_reason, stored, &answers)?;
    Ok((id, scan, checked))
}

/// The stored payments of the invoice in the row `id`, each with the mark whether the wallet agrees with its
/// place now, whoever read it and when. One without the mark serves, confirms and pays out nothing.
pub(crate) fn marked_payments(tx: &Transaction<'_>, id: i64) -> Result<Vec<Payment>, DbError> {
    let mut payments = stored_payments(tx, id)?;
    for payment in &mut payments {
        payment.agreed = agrees(tx, &payment.txid, payment.paid.place)?;
    }
    Ok(payments)
}

/// How far a source is, and what was read of it.
struct Answers<'a> {
    scan: &'a Scan,
    since: ReadingNumber,
    readings: &'a [Reading],
}

fn check_answers(
    params: &ChainParams,
    invoice: &Invoice,
    receiver: &[u8; 43],
    last_reason: Option<ReviewReason>,
    stored: Vec<Payment>,
    answers: &Answers<'_>,
) -> Result<Checked, CheckError> {
    let terms = Terms {
        nonce: &invoice.nonce,
        receiver,
        amount_zat: invoice.amount_zat,
        heights: invoice.heights,
        last_reason,
    };
    let (scan, since) = (answers.scan, answers.since);
    check_payment(params, &terms, scan, stored, since, answers.readings)
}

/// The id of the row of an invoice, and the receiver of its merchant.
fn id_and_receiver(tx: &Transaction<'_>, invoice: &Invoice) -> Result<(i64, [u8; 43]), DbError> {
    let sql = "SELECT i.id, m.receiver FROM invoice i JOIN merchant m ON m.id = i.merchant_id \
        WHERE i.nonce = ?1";
    let row = tx.query_row(sql, [&invoice.nonce], |row| Ok((row.get(0)?, row.get(1)?)));
    Ok(row?)
}

fn stored_scan(tx: &Transaction<'_>) -> Result<Scan, DbError> {
    let sql = "SELECT scanned_height, decided_height, tip FROM scan";
    let scan = tx.query_row(sql, [], |row| {
        Ok(Scan {
            scanned: row.get(0)?,
            decided: row.get(1)?,
            tip: row.get(2)?,
        })
    });
    Ok(scan?)
}

/// A payment that is in time and deep. It has no `Debug`: the transaction leads to the invoice.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct Deep {
    pub txid: [u8; TXID_BYTES],
    pub height: u32,
    pub value_zat: u64,
}

/// Those of `payments` that are deep in `scan`, in the same order: the bound on how many payments are kept
/// depends on it.
fn deep_of(
    params: &ChainParams,
    heights: &InvoiceHeights,
    scan: &Scan,
    payments: &[Payment],
) -> Vec<Deep> {
    let is_deep = |p: &&Payment| {
        let place = p.paid.place;
        place.is_deep(params, heights, scan.scanned, scan.tip)
    };
    let deep = payments.iter().filter(is_deep);
    deep.filter_map(|payment| {
        mined_height(payment.paid.place).map(|height| Deep {
            txid: payment.txid,
            height,
            value_zat: payment.paid.value_zat.get(),
        })
    })
    .collect()
}

/// The deep payments of the invoice in the row `id` that the wallet agrees with, in the order they were
/// stored.
pub(crate) fn deep_payments(
    tx: &Transaction<'_>,
    params: &ChainParams,
    id: i64,
    invoice: &Invoice,
) -> Result<Vec<Deep>, DbError> {
    let mut payments = marked_payments(tx, id)?;
    payments.retain(|payment| payment.agreed);
    let scan = stored_scan(tx)?;
    Ok(deep_of(params, &invoice.heights, &scan, &payments))
}

/// Whether those of these [`marked_payments`] that the wallet agrees with confirm the invoice at the stored
/// heights. It writes nothing.
pub(crate) fn confirms(
    tx: &Transaction<'_>,
    params: &ChainParams,
    invoice: &Invoice,
    payments: Vec<Payment>,
) -> Result<bool, ApplyError> {
    let (_, receiver) = id_and_receiver(tx, invoice)?;
    let scan = stored_scan(tx)?;
    let answers = Answers {
        scan: &scan,
        since: ReadingNumber::FIRST,
        readings: &[],
    };
    let checked = check_answers(params, invoice, &receiver, None, payments, &answers)?;
    Ok(checked.current == View::Confirmed)
}

/// What another source says of an invoice, by its own tip and by `readings` of it alone: its deep
/// payments when they confirm the invoice, and `None` when they do not. It writes nothing.
pub(crate) fn second_opinion(
    tx: &Transaction<'_>,
    params: &ChainParams,
    invoice: &Invoice,
    tip: u32,
    readings: &[Reading],
) -> Result<Option<Vec<Deep>>, ApplyError> {
    let (_, receiver) = id_and_receiver(tx, invoice)?;
    let scan = Scan {
        scanned: Some(tip),
        decided: None,
        tip: Some(tip),
    };
    let answers = Answers {
        scan: &scan,
        since: ReadingNumber::FIRST,
        readings,
    };
    let checked = check_answers(params, invoice, &receiver, None, Vec::new(), &answers)?;
    let confirmed = checked.decision.view == View::Confirmed;
    Ok(confirmed.then(|| deep_of(params, &invoice.heights, &scan, &checked.payments)))
}

/// What a state does with a view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Stay,
    /// Through each of these states, in this order.
    Move(&'static [State]),
    /// UNDER_REVIEW stays, with the reason and the payments of now.
    Evidence,
    /// No state follows from this. The operator is told and nothing is written.
    Report,
}

/// The one table of section 3: the state of an invoice against what its payments say.
const fn step(from: State, view: View) -> Step {
    use State::{Confirmed, Expired, Seen, UnderReview, Underpaid};
    match (from, view) {
        (State::Created, View::Nothing | View::Unchanged)
        | (Underpaid, View::Underpaid | View::Unchanged)
        | (Seen, View::Seen | View::Unchanged)
        | (Confirmed, View::Confirmed)
        | (Expired, View::Nothing | View::Expired) => Step::Stay,

        (State::Created, View::Underpaid) => Step::Move(&[Underpaid]),
        (State::Created, View::Expired) => Step::Move(&[Expired]),
        (State::Created | Underpaid | UnderReview, View::Seen) => Step::Move(&[Seen]),
        (State::Created | Underpaid | UnderReview, View::Confirmed) => {
            Step::Move(&[Seen, Confirmed])
        }
        (Seen, View::Confirmed) => Step::Move(&[Confirmed]),
        // The payment is not deep any more. Also when it left its block and no reason for a review is
        // true yet: nothing is paid out from SEEN.
        (Confirmed, View::Seen | View::Unchanged) => Step::Move(&[Seen]),
        (State::Created | Underpaid | Seen | Confirmed, View::UnderReview(_)) => {
            Step::Move(&[UnderReview])
        }
        (UnderReview, View::UnderReview(_)) => Step::Evidence,

        // From here on the payout worker moves the invoice.
        (
            State::Settling | State::FailedPayout | State::Settled | State::PayoutMismatch,
            View::Seen | View::Confirmed,
        ) => Step::Stay,

        (Underpaid, View::Nothing | View::Expired)
        | (Seen | Confirmed, View::Nothing | View::Underpaid | View::Expired)
        | (UnderReview, View::Nothing | View::Underpaid | View::Expired | View::Unchanged)
        | (
            Expired,
            View::Underpaid | View::Seen | View::Confirmed | View::UnderReview(_) | View::Unchanged,
        )
        | (
            State::Settling | State::FailedPayout | State::Settled | State::PayoutMismatch,
            View::Nothing
            | View::Underpaid
            | View::UnderReview(_)
            | View::Expired
            | View::Unchanged,
        ) => Step::Report,
    }
}

/// Moves the row of an invoice as [`step`] says, with the evidence of a review.
fn transition(
    tx: &Transaction<'_>,
    id: i64,
    invoice: &Invoice,
    scan: &Scan,
    checked: Checked,
    since: ReadingNumber,
    moves: Moves,
) -> Result<Applied, ApplyError> {
    let Checked {
        payments,
        decision,
        served_by,
        current,
        mut reports,
    } = checked;
    let found = || {
        let heights = &invoice.heights;
        payments.iter().filter(|p| p.paid.is_found(heights))
    };
    let confirmed = invoice.state == State::Confirmed;
    let closes = invoice.state == State::Created && decision.view == View::Expired;
    let view = match moves {
        Moves::All if !closes => Some(decision.view),
        Moves::Open => (!closes).then_some(decision.view),
        Moves::Back if confirmed => (current != View::Confirmed).then_some(View::Seen),
        Moves::All | Moves::Back => {
            let open = matches!(
                invoice.state,
                State::Created | State::Underpaid | State::Seen
            );
            let ends = closes || (open && matches!(decision.view, View::UnderReview(_)));
            // A payment that is gone is a reason for a review at any height, so the height is asked for.
            let over = scan
                .decided
                .is_some_and(|at| invoice.heights.scan_passed_lifetime(at));
            (ends && over && !waits_for_a_payment(tx, id, since)?).then_some(decision.view)
        }
    };
    // From CONFIRMED to SEEN is a step back.
    let rises = !confirmed && matches!(view, Some(View::Seen | View::Confirmed));
    let step = match view.map_or(Step::Stay, |view| step(invoice.state, view)) {
        Step::Move(_) if rises && current != decision.view => Step::Stay,
        step => step,
    };
    let mut state = invoice.state;
    match step {
        Step::Stay | Step::Evidence => {}
        Step::Move(states) => {
            for next in states {
                if !set_state(tx, id, state, *next)? {
                    return Err(DbError::Corrupt("state").into());
                }
                state = *next;
            }
        }
        Step::Report => {
            let reason = match invoice.state {
                State::Expired => ReportReason::AfterExpired,
                _ => ReportReason::NoMove,
            };
            reports.extend(found().map(|payment| Report::of_payment(payment, reason)));
        }
    }
    if let (Step::Move(_) | Step::Evidence, Some(View::UnderReview(reason))) = (step, view) {
        tx.execute(
            "INSERT INTO review (invoice_id, reason, received_zat, at_tip) VALUES (?1, ?2, ?3, ?4) \
            ON CONFLICT (invoice_id) DO UPDATE SET reason = excluded.reason, \
            received_zat = excluded.received_zat, at_tip = excluded.at_tip",
            params![id, reason.name(), decision.received_zat, scan.tip],
        )?;
        for payment in found() {
            tx.execute(
                "INSERT INTO review_tx (invoice_id, txid, mined_height) VALUES (?1, ?2, ?3) \
                ON CONFLICT (invoice_id, txid) DO UPDATE SET mined_height = excluded.mined_height",
                params![id, payment.txid, mined_height(payment.paid.place)],
            )?;
        }
    }
    Ok(Applied {
        state,
        may_serve: decision.may_serve,
        served_by,
        reports,
    })
}

/// Whether a payment of the invoice was not read since `since` and was not missed twice yet: the source can
/// be silent once, and the wallet can still have the blocks from before a reorganisation.
fn waits_for_a_payment(
    tx: &Transaction<'_>,
    id: i64,
    since: ReadingNumber,
) -> Result<bool, DbError> {
    let unread = unread(tx, id, since)?;
    Ok(unread.iter().any(|(_, missed)| *missed < 2))
}

/// Whether each payment of the invoice was read since `since`, with these readings, which are not stored yet.
/// The caller asked for `asked` payments, and one without a reading that it can use is not read, also when
/// another one stored a reading of it in between. The rows are asked under the write lock of `tx`: a call can
/// have stored a payment that the caller does not know of.
pub(crate) fn every_payment_is_read(
    tx: &Transaction<'_>,
    id: i64,
    since: ReadingNumber,
    asked: usize,
    readings: &[Reading],
) -> Result<bool, DbError> {
    if readings.len() < asked {
        return Ok(false);
    }
    let unread = unread(tx, id, since)?;
    let is_in = |txid| readings.iter().any(|reading| reading.txid == txid);
    Ok(unread.into_iter().all(|(txid, _)| is_in(txid)))
}

/// The payments of the invoice that have no stored reading since `since`, each with how often it was missed.
fn unread(
    tx: &Transaction<'_>,
    id: i64,
    since: ReadingNumber,
) -> Result<Vec<([u8; TXID_BYTES], u32)>, DbError> {
    let sql = "SELECT txid, missed FROM payment WHERE invoice_id = ?1 AND reading < ?2";
    let mut statement = tx.prepare(sql)?;
    let rows = statement.query_map(params![id, since.0], |row| Ok((row.get(0)?, row.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The one write of a state. It says whether the row `id` was in `from` and is in `to` now. A move that
/// section 3 does not have is an error, whatever the row holds.
fn set_state(tx: &Transaction<'_>, id: i64, from: State, to: State) -> Result<bool, DbError> {
    if !from.can_become(to) {
        return Err(DbError::Corrupt("state"));
    }
    let sql = "UPDATE invoice SET state = ?3 WHERE id = ?1 AND state = ?2";
    Ok(tx.execute(sql, params![id, from.name(), to.name()])? == 1)
}

/// Moves an invoice on the way of its payout: from CONFIRMED into SETTLING, and on from there. The
/// payments make every other move ([`apply`]). It says whether the row was in `from`.
pub(crate) fn payout_move(
    tx: &Transaction<'_>,
    id: i64,
    from: State,
    to: State,
) -> Result<bool, DbError> {
    let of_a_payout = |state| {
        matches!(
            state,
            State::Settling | State::FailedPayout | State::Settled | State::PayoutMismatch
        )
    };
    if !of_a_payout(to) {
        return Err(DbError::Corrupt("state"));
    }
    set_state(tx, id, from, to)
}

fn stored_reason(tx: &Transaction<'_>, id: i64) -> Result<ReviewReason, DbError> {
    let sql = "SELECT reason FROM review WHERE invoice_id = ?1";
    let reason: Option<String> = tx.query_row(sql, [id], |row| row.get(0)).optional()?;
    reason
        .and_then(|name| ReviewReason::from_name(&name))
        .ok_or(DbError::Corrupt("review"))
}

/// Puts an invoice behind all the others. The lowest number of its payments says when it is asked about, so
/// all of them get the same new one.
pub(crate) fn used_its_turn(tx: &Transaction<'_>, id: i64) -> Result<(), DbError> {
    let number = next_reading(tx)?;
    let sql = "UPDATE payment SET tried = ?2 WHERE invoice_id = ?1";
    tx.execute(sql, params![id, number.0])?;
    Ok(())
}

/// Counts a payment as missed, unless it was read since `since`. Gives how often it was missed since its
/// last reading.
pub(crate) fn miss(
    tx: &Transaction<'_>,
    id: i64,
    txid: &[u8; TXID_BYTES],
    since: ReadingNumber,
) -> Result<u32, DbError> {
    let sql = "UPDATE payment SET missed = missed + (reading < ?3) \
        WHERE invoice_id = ?1 AND txid = ?2 RETURNING missed";
    Ok(tx.query_row(sql, params![id, txid, since.0], |row| row.get(0))?)
}

const fn place_name(place: Place) -> &'static str {
    match place {
        Place::Mined(_) => "mined",
        Place::Mempool => "mempool",
        Place::NotOnChain => "not_on_chain",
        Place::Gone => "gone",
    }
}

fn place_of(name: &str, mined_height: Option<u32>) -> Option<Place> {
    match (name, mined_height) {
        ("mined", Some(height)) => Some(Place::Mined(height)),
        ("mempool", None) => Some(Place::Mempool),
        ("not_on_chain", None) => Some(Place::NotOnChain),
        ("gone", None) => Some(Place::Gone),
        _ => None,
    }
}

/// The payments of the invoice in the row `id`, in the order they were stored.
pub(crate) fn stored_payments(tx: &Transaction<'_>, id: i64) -> Result<Vec<Payment>, DbError> {
    let mut statement = tx.prepare(
        "SELECT txid, value_zat, place, mined_height, seen_mined, first_seen_decided, reading \
        FROM payment WHERE invoice_id = ?1 ORDER BY id",
    )?;
    let mut rows = statement.query([id])?;
    let mut payments = Vec::new();
    while let Some(row) = rows.next()? {
        let place: String = row.get("place")?;
        let place = place_of(&place, row.get("mined_height")?);
        payments.push(Payment {
            txid: row.get("txid")?,
            paid: Paid {
                value_zat: row.get("value_zat")?,
                place: place.ok_or(DbError::Corrupt("payment"))?,
                seen_mined: row.get("seen_mined")?,
                first_seen: row.get("first_seen_decided")?,
            },
            reading: ReadingNumber(row.get("reading")?),
            // Whoever decides by the rows asks the wallet's list first, as `check` does.
            agreed: false,
        });
    }
    Ok(payments)
}

/// A new payment takes the last number given out, however old its reading is. After that only
/// [`used_its_turn`] writes its turn.
fn store_payment(tx: &Transaction<'_>, id: i64, payment: &Payment) -> Result<(), DbError> {
    tx.execute(
        "INSERT INTO payment (invoice_id, txid, value_zat, place, mined_height, seen_mined, \
        first_seen_decided, reading, tried) \
        VALUES (:invoice_id, :txid, :value_zat, :place, :mined_height, :seen_mined, \
        :first_seen_decided, :reading, (SELECT last_reading FROM scan)) \
        ON CONFLICT (invoice_id, txid) DO UPDATE SET place = excluded.place, \
        mined_height = excluded.mined_height, seen_mined = excluded.seen_mined, \
        missed = iif(excluded.reading > payment.reading, 0, payment.missed), \
        reading = excluded.reading",
        named_params! {
            ":invoice_id": id,
            ":txid": payment.txid,
            ":value_zat": payment.paid.value_zat,
            ":place": place_name(payment.paid.place),
            ":mined_height": mined_height(payment.paid.place),
            ":seen_mined": payment.paid.seen_mined,
            ":first_seen_decided": payment.paid.first_seen,
            ":reading": payment.reading.0,
        },
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const VIEWS: [View; 7] = [
        View::Nothing,
        View::Underpaid,
        View::Seen,
        View::Confirmed,
        View::UnderReview(ReviewReason::Late),
        View::Expired,
        View::Unchanged,
    ];

    /// The payout makes only the moves of a payout, also when the table of the states has another one.
    #[test]
    fn a_payout_moves_an_invoice_to_no_state_of_a_payment() {
        let mut conn = Connection::open_in_memory().unwrap();
        let table =
            "CREATE TABLE invoice (id INTEGER, state TEXT); INSERT INTO invoice VALUES (1, ?)";
        let sql = table.replace('?', &format!("'{}'", State::Seen.name()));
        conn.execute_batch(&sql).unwrap();
        let tx = conn.transaction().unwrap();
        assert!(State::Seen.can_become(State::Confirmed));
        assert!(payout_move(&tx, 1, State::Seen, State::Confirmed).is_err());
        assert!(set_state(&tx, 1, State::Seen, State::Confirmed).unwrap());
        assert!(payout_move(&tx, 1, State::Confirmed, State::Settling).unwrap());
    }

    /// The state whose name a view has. The other two views are no state.
    fn named(view: View) -> Option<State> {
        match view {
            View::Underpaid => Some(State::Underpaid),
            View::Seen => Some(State::Seen),
            View::Confirmed => Some(State::Confirmed),
            View::UnderReview(_) => Some(State::UnderReview),
            View::Expired => Some(State::Expired),
            View::Nothing | View::Unchanged => None,
        }
    }

    #[test]
    fn every_step_follows_the_table_of_states() {
        let watched = |state: State| {
            let heights = pay_core::params::TESTNET.invoice_heights(0);
            state.is_watched(&pay_core::params::TESTNET, &heights, None)
        };
        for from in State::ALL.iter().copied() {
            for view in VIEWS {
                let to = named(view);
                match step(from, view) {
                    Step::Move(states) => {
                        assert!(watched(from), "{from} is not moved by its payments");
                        let mut at = from;
                        for next in states {
                            assert!(at.can_become(*next), "{at} to {next}");
                            assert!(at.is_payable() || !next.is_payable(), "{at} to {next}");
                            at = *next;
                        }
                        let back = (from, view) == (State::Confirmed, View::Unchanged);
                        let end = if back { Some(State::Seen) } else { to };
                        assert_eq!(Some(at), end, "{from} with {view:?}");
                    }
                    Step::Stay if watched(from) => {
                        assert!(to.is_none() || to == Some(from), "{from} with {view:?}");
                    }
                    // Nothing the table of states allows is left out.
                    Step::Report if watched(from) => {
                        let left_out = to.is_some_and(|to| from.can_become(to));
                        assert!(!left_out, "{from} with {view:?}");
                    }
                    Step::Evidence => assert_eq!((from, to), (State::UnderReview, Some(from))),
                    Step::Stay | Step::Report => {}
                }
            }
        }
    }
}
