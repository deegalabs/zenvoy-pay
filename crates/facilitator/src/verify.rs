//! Which outputs of a transaction pay an invoice, and what that makes of it (`spec/v1.md` rules V3
//! and V4).
//!
//! The one place that compares the memo and the receiver of an output with an invoice. Nothing here
//! asks a network or a database: [`crate::invoice::apply`] is the only caller.

use std::num::NonZeroU64;

use pay_core::invoice::{decide, Decision, Facts, Paid, Place, ReviewReason, SumTooLarge, View};
use pay_core::memo;
use pay_core::params::{ChainParams, InvoiceHeights};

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
    /// [`CheckError::Sum`]. What one transaction pays can be over the largest amount a row holds, too.
    Sum,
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
            Self::Sum => "sum",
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

    let decide_from = |first: Option<ReadingNumber>| {
        let used = payments.iter().filter(|p| Some(p.reading) >= first);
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
    let all = decide_from(None)?;
    let current = decide_from(Some(since))?;
    let mut present = payments.iter().filter(|p| p.reading >= since);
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
