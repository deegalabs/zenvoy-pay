//! What a merchant's request is checked against (`spec/v1.md` section 1): the invoice of its nonce,
//! the digest of the request, the payments of the invoice, and whether it was served.
//!
//! [`check_payment`] is the one place that compares the memo and the receiver of an output with an
//! invoice. It asks no network and no database, and only [`crate::invoice`] calls it.

use std::num::NonZeroU64;

use pay_core::invoice::{decide, Decision, Facts, Paid, Place, ReviewReason, SumTooLarge, View};
use pay_core::memo;
use pay_core::params::{ChainParams, InvoiceHeights};
use rusqlite::{params, OptionalExtension, Transaction};

use crate::db::{DbError, NOT_REFUSED};
use crate::invoice::{self, Invoice};
use crate::merchant::MerchantId;

/// The bytes of the memo field of an output.
pub const MEMO_BYTES: usize = 512;

/// Transactions stored for one invoice. A further one is stored only when it alone reaches the
/// amount.
pub const MAX_TRANSACTIONS: usize = 16;

/// Transactions stored for one invoice at the very most, whatever each of them pays.
pub const MOST_TRANSACTIONS: usize = 32;

/// The largest amount that a row holds, as a number of the database has a sign. It is far above every
/// amount that is possible on the chain.
pub(crate) const MAX_STORED: u64 = i64::MAX as u64;

/// One shielded output that was made for an account of the facilitator.
#[derive(Clone, PartialEq, Eq)]
pub struct Output {
    /// The position of the output in its transaction.
    pub action: u32,
    pub receiver: [u8; 43],
    pub value_zat: u64,
    pub memo: Box<[u8; MEMO_BYTES]>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // The memo holds the nonce (rule F8), and the receiver says who was paid.
        f.debug_struct("Output")
            .field("action", &self.action)
            .field("value_zat", &self.value_zat)
            .finish_non_exhaustive()
    }
}

/// The place of a reading among all readings: a later one has a higher number, whatever chain tip the
/// source reported. [`crate::invoice::begin_reading`] gives it out before the source is asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ReadingNumber(pub(crate) i64);

impl ReadingNumber {
    /// Every reading that was given out has this number or a higher one.
    pub(crate) const FIRST: Self = Self(1);
}

/// What a source answered about one transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reading {
    pub number: ReadingNumber,
    pub txid: [u8; 32],
    pub place: Place,
    /// Every output to the merchant's account, those for another invoice or receiver too. Empty for
    /// [`Place::Gone`]: there are no bytes to read then.
    pub outputs: Vec<Output>,
}

/// What one transaction pays to an invoice, as its row holds it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Payment {
    pub txid: [u8; 32],
    pub paid: Paid,
    pub reading: ReadingNumber,
    /// Whether the wallet agrees with the place. While it does not, the payment does not count as read,
    /// whatever the caller asks for. The number stays, so that no older reading takes its place.
    pub agreed: bool,
}

/// How far the chain was read (the table `scan`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Scan {
    pub scanned: Option<u32>,
    pub decided: Option<u32>,
    pub tip: Option<u32>,
}

/// Why the operator is told about a transaction.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReportReason {
    /// An output has the memo of the invoice and another receiver than its merchant's.
    OtherReceiver,
    /// The invoice holds [`MAX_TRANSACTIONS`] now.
    BoundReached,
    /// The invoice held [`MAX_TRANSACTIONS`] already and this one is under the amount, or it held
    /// [`MOST_TRANSACTIONS`]. This one is not stored and does not count.
    OverBound,
    /// A payment of an invoice that is EXPIRED.
    AfterExpired,
    /// The payments say something that the state of the invoice cannot follow.
    NoMove,
    /// An output to an account of the facilitator names no invoice.
    NoInvoice,
    /// Outputs to an account of the facilitator in a pool that no payment is made in.
    OtherPool,
    /// The wallet lists the transaction, or it is a payment that is stored, and it could not be read in
    /// more than one step.
    NotRead,
    /// The wallet and the source give the transaction another place.
    OtherPlace,
    /// The source gave bytes that are not the transaction it was asked for.
    OtherBytes,
    /// [`CheckError::OtherAmount`].
    OtherAmount,
    /// More than the amount may have been paid in time. The amount of the report is what is above it, of
    /// this transaction. It is a hint and no account: after a reorganisation it can be too much, or
    /// missing. The payout is the one of the invoice, and nothing is paid back.
    Surplus,
    /// [`CheckError::Sum`]. What one transaction pays can be over the largest amount a row holds, too.
    Sum,
    /// A payment of an invoice that was refused after a restore. Whether its payer was served before the
    /// restore is not known. Once for each invoice, with the transaction and the amount of the payment that
    /// was stored first of those that are on the chain or can come there.
    RefusedInvoice,
}

impl ReportReason {
    /// The text a database stores.
    pub const fn name(self) -> &'static str {
        match self {
            Self::OtherReceiver => "other_receiver",
            Self::BoundReached => "bound_reached",
            Self::OverBound => "over_bound",
            Self::AfterExpired => "after_expired",
            Self::NoMove => "no_move",
            Self::NoInvoice => "no_invoice",
            Self::OtherPool => "other_pool",
            Self::NotRead => "not_read",
            Self::OtherPlace => "other_place",
            Self::OtherBytes => "other_bytes",
            Self::OtherAmount => "other_amount",
            Self::Surplus => "possible_surplus",
            Self::Sum => "sum",
            Self::RefusedInvoice => "refused_invoice",
        }
    }
}

/// What the operator is to be told. It changes no invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub txid: [u8; 32],
    /// The output it is about, or `None` for the transaction as a whole.
    pub action: Option<u32>,
    pub value_zat: u64,
    pub mined_height: Option<u32>,
    pub reason: ReportReason,
}

impl Report {
    pub(crate) fn of_payment(payment: &Payment, reason: ReportReason) -> Self {
        Self {
            txid: payment.txid,
            action: None,
            value_zat: payment.paid.value_zat.get(),
            mined_height: mined_height(payment.paid.place),
            reason,
        }
    }
}

pub(crate) const fn mined_height(place: Place) -> Option<u32> {
    match place {
        Place::Mined(height) => Some(height),
        Place::Mempool | Place::NotOnChain | Place::Gone => None,
    }
}

/// The invoice a payment is checked against. Every value is from the stored rows.
#[derive(Clone, Copy)]
pub struct Terms<'a> {
    pub nonce: &'a str,
    /// The raw receiver of the invoice's own merchant.
    pub receiver: &'a [u8; 43],
    pub amount_zat: u64,
    pub heights: InvoiceHeights,
    /// The stored reason, only while the invoice is UNDER_REVIEW.
    pub last_reason: Option<ReviewReason>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Checked {
    /// The payments of the invoice, with the readings in them.
    pub payments: Vec<Payment>,
    pub decision: Decision,
    /// The first of the payments of the present readings that are enough to serve the request.
    pub served_by: Option<[u8; 32]>,
    /// What the payments of the present readings say alone.
    pub current: View,
    pub reports: Vec<Report>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CheckError {
    #[error(transparent)]
    Sum(#[from] SumTooLarge),
    #[error("a transaction pays another amount than it did when it was stored")]
    OtherAmount { txid: [u8; 32] },
}

/// An invoice whose nonce a merchant may still use, as its rows are now.
#[derive(Debug, Clone)]
pub(crate) struct Loaded {
    pub(crate) id: i64,
    /// The account the merchant is paid in.
    pub(crate) account: u32,
    pub(crate) is_served: bool,
    pub(crate) invoice: Invoice,
}

/// The invoice of `nonce`, when it is one of `merchant` and a proof for it is still accepted while the
/// chain tip is at `tip` (rules V1 and F5). `merchant` is the one whose key signed the call.
///
/// The row of another merchant's invoice is not read: whatever is in it, the answer is the one for a
/// nonce that nobody has. A row that was refused after a restore is none either (rule V6), and so is
/// one of the merchant's own that this program would not have written: for that one the log tells the
/// operator the number of the row, never the nonce.
pub(crate) fn load_invoice(
    tx: &Transaction<'_>,
    merchant: MerchantId,
    nonce: &str,
    tip: u32,
) -> Result<Option<Loaded>, DbError> {
    let sql = format!(
        "SELECT i.id, m.account, i.served_at_ms IS NOT NULL FROM invoice i \
        JOIN merchant m ON m.id = i.merchant_id \
        WHERE i.nonce = ?1 AND i.merchant_id = ?2 AND {NOT_REFUSED}"
    );
    let found = tx.query_row(&sql, params![nonce, merchant.row_id()], |row| {
        Ok((row.get(0)?, row.get(1)?, row.get(2)?))
    });
    let Some((id, account, is_served)) = found.optional()? else {
        return Ok(None);
    };
    let invoice = match invoice::find(tx, nonce) {
        Ok(Some(invoice)) => invoice,
        Ok(None) => return Ok(None),
        Err(DbError::Corrupt(cause)) => {
            tracing::error!(cause, invoice = id, "the row of an invoice cannot be read");
            return Ok(None);
        }
        Err(error) => return Err(error),
    };
    let loaded = Loaded {
        id,
        account,
        is_served,
        invoice,
    };
    Ok(Some(loaded).filter(|loaded| loaded.invoice.heights.accepts_proof_at(tip)))
}

/// Whether the request with this digest is the one the invoice was issued for (rule V2).
pub(crate) fn check_digest(invoice: &Invoice, request_digest: &[u8; 32]) -> bool {
    invoice.request_digest == *request_digest
}

/// Marks the invoice in the row `id` as served (rule V6), and says whether it did: not when it was
/// served before, and not when it was refused after a restore.
/// Only then may the caller answer `serve`, and only after `tx` is committed.
pub(crate) fn serve_once(tx: &Transaction<'_>, id: i64, now_ms: i64) -> Result<bool, DbError> {
    let sql = format!(
        "UPDATE invoice SET served_at_ms = ?2 \
        WHERE id = ?1 AND served_at_ms IS NULL AND {NOT_REFUSED}"
    );
    Ok(tx.execute(&sql, params![id, now_ms])? == 1)
}

/// Puts `readings` into the stored payments of an invoice and decides what they say together.
///
/// An output counts when its memo is the invoice's and its receiver is the merchant's (V3). What
/// counts of one transaction is one payment, and the payments together are compared with the amount
/// (V4). An output has one memo, so it counts for one invoice.
///
/// `since` is the number of the first present reading. An earlier one may be out of date: the request
/// is not served by it, and [`Checked::current`] is the view without it.
pub fn check_payment(
    params: &ChainParams,
    terms: &Terms<'_>,
    scan: &Scan,
    stored: Vec<Payment>,
    since: ReadingNumber,
    readings: &[Reading],
) -> Result<Checked, CheckError> {
    let mut payments = stored;
    let mut reports = Vec::new();
    for reading in readings {
        let mined = mined_height(reading.place);
        let mut value = 0u64;
        for output in &reading.outputs {
            if !memo::pays(&output.memo[..], terms.nonce) {
                continue;
            }
            if output.receiver == *terms.receiver {
                let sum = value.checked_add(output.value_zat);
                value = sum.filter(|sum| *sum <= MAX_STORED).ok_or(SumTooLarge)?;
            } else if output.value_zat > 0 {
                reports.push(Report {
                    txid: reading.txid,
                    action: Some(output.action),
                    value_zat: output.value_zat,
                    mined_height: mined,
                    reason: ReportReason::OtherReceiver,
                });
            }
        }

        if let Some(known) = payments.iter_mut().find(|p| p.txid == reading.txid) {
            // The id of a transaction stands for all its outputs, so the sum cannot differ.
            if reading.place != Place::Gone && value != known.paid.value_zat.get() {
                let txid = reading.txid;
                return Err(CheckError::OtherAmount { txid });
            }
            // This stays true whatever is read later, so the order of the readings does not matter.
            known.paid.seen_mined |= mined.is_some();
            if reading.number > known.reading {
                known.paid.place = reading.place;
                known.reading = reading.number;
                known.agreed = true;
            }
            continue;
        }
        let Some(value_zat) = NonZeroU64::new(value) else {
            continue;
        };
        let payment = Payment {
            txid: reading.txid,
            paid: Paid {
                value_zat,
                place: reading.place,
                seen_mined: mined.is_some(),
                first_seen: scan.decided,
            },
            reading: reading.number,
            agreed: true,
        };
        let held = payments.len();
        if held >= MOST_TRANSACTIONS || (held >= MAX_TRANSACTIONS && value < terms.amount_zat) {
            reports.push(Report::of_payment(&payment, ReportReason::OverBound));
            continue;
        }
        payments.push(payment);
        if payments.len() == MAX_TRANSACTIONS {
            reports.push(Report::of_payment(&payment, ReportReason::BoundReached));
        }
    }

    reports.extend(surplus(terms, &payments));

    let is_present = |p: &&Payment| p.agreed && p.reading >= since;
    let decide_of = |used: &mut dyn Iterator<Item = &Payment>| {
        let paid: Vec<Paid> = used.map(|payment| payment.paid).collect();
        decide(
            params,
            &Facts {
                amount_zat: terms.amount_zat,
                heights: terms.heights,
                decided: scan.decided,
                scanned: scan.scanned,
                tip: scan.tip,
                payments: &paid,
                last_reason: terms.last_reason,
            },
        )
    };
    let all = decide_of(&mut payments.iter())?;
    let current = decide_of(&mut payments.iter().filter(is_present))?;
    let mut present = payments.iter().filter(is_present);
    let served_by = current.served_by.and_then(|first| present.nth(first));
    Ok(Checked {
        served_by: served_by.map(|payment| payment.txid),
        payments,
        decision: Decision {
            may_serve: current.may_serve,
            served_by: None,
            ..all
        },
        current: current.view,
        reports,
    })
}

/// What the payments in blocks up to E are above the amount, in the order they were stored. One that the
/// wallet does not agree with does not count: another payment can be in its place.
fn surplus(terms: &Terms<'_>, payments: &[Payment]) -> Vec<Report> {
    let mut reports = Vec::new();
    let mut left = terms.amount_zat;
    let counts = |p: &&Payment| {
        let height = mined_height(p.paid.place);
        p.agreed && height.is_some_and(|height| terms.heights.mined_in_time(height))
    };
    for payment in payments.iter().filter(counts) {
        let value = payment.paid.value_zat.get();
        let above = value.saturating_sub(left);
        left = left.saturating_sub(value);
        if above > 0 {
            reports.push(Report {
                value_zat: above,
                ..Report::of_payment(payment, ReportReason::Surplus)
            });
        }
    }
    reports
}

#[cfg(test)]
mod tests {
    use super::*;

    /// On tables with nothing but the columns, so that the update alone is what refuses.
    const TABLE: &str = "CREATE TABLE invoice (id INTEGER PRIMARY KEY, served_at_ms INTEGER, \
        refused_at_ms INTEGER); INSERT INTO invoice (id) VALUES (1), (2)";

    #[test]
    fn an_invoice_is_marked_as_served_by_one_update_only() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(TABLE).unwrap();
        let tx = db.transaction().unwrap();
        assert!(serve_once(&tx, 1, 5).unwrap());
        assert!(!serve_once(&tx, 1, 6).unwrap());
        assert!(!serve_once(&tx, 3, 6).unwrap());
        let sql = "SELECT group_concat(ifnull(served_at_ms, '-')) FROM invoice";
        let marks: String = tx.query_row(sql, [], |row| row.get(0)).unwrap();
        assert_eq!(marks, "5,-");
    }

    #[test]
    fn a_refused_invoice_is_never_marked_as_served() {
        let mut db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(TABLE).unwrap();
        let tx = db.transaction().unwrap();
        let refuse = "UPDATE invoice SET refused_at_ms = 4 WHERE id = 1";
        tx.execute(refuse, []).unwrap();
        assert!(!serve_once(&tx, 1, 5).unwrap());
        assert!(serve_once(&tx, 2, 5).unwrap());
        let sql = "SELECT group_concat(ifnull(served_at_ms, '-')) FROM invoice";
        let marks: String = tx.query_row(sql, [], |row| row.get(0)).unwrap();
        assert_eq!(marks, "-,5");
    }
}
