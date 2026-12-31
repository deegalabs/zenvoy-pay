//! The states of an invoice (`spec/v1.md` section 3).
//!
//! `spec/vectors/states.json` holds the same table for other implementations. `crates/core/tests/invoice.rs`
//! fails when the states, next states, marks or review reasons differ between this file, the vectors
//! and the text.

use std::fmt;
use std::num::NonZeroU64;

use crate::params::{ChainParams, InvoiceHeights};
use crate::settlement::PayoutState;

/// Writes an enum, the list of its variants and their names from one list, so that none can be left out.
macro_rules! named {
    ($(#[$doc:meta])* $type:ident { $($variant:ident => $name:literal,)+ }) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum $type {
            $($variant,)+
        }

        impl $type {
            pub const ALL: &[Self] = &[$(Self::$variant,)+];

            /// The text a database stores and the page receives.
            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $name,)+
                }
            }

            /// The value that a stored text names.
            pub fn from_name(name: &str) -> Option<Self> {
                Self::ALL.iter().copied().find(|value| value.name() == name)
            }
        }
    };
}

named! {
    /// Where an invoice stands. "Served" is not a state: it is a mark of its own on the invoice.
    State {
        Created => "CREATED",
        Underpaid => "UNDERPAID",
        Seen => "SEEN",
        Confirmed => "CONFIRMED",
        UnderReview => "UNDER_REVIEW",
        Settling => "SETTLING",
        FailedPayout => "FAILED_PAYOUT",
        Settled => "SETTLED",
        PayoutMismatch => "PAYOUT_MISMATCH",
        Expired => "EXPIRED",
    }
}

named! {
    /// Why an invoice is UNDER_REVIEW.
    ReviewReason {
        Late => "late",
        Dropped => "dropped",
        Underpaid => "underpaid",
    }
}

impl State {
    /// The states that may follow this one. None for a final state.
    pub const fn next(self) -> &'static [Self] {
        match self {
            Self::Created => &[
                Self::Underpaid,
                Self::Seen,
                Self::UnderReview,
                Self::Expired,
            ],
            Self::Underpaid => &[Self::Seen, Self::UnderReview],
            Self::Seen => &[Self::Confirmed, Self::UnderReview],
            Self::Confirmed => &[Self::Settling, Self::Seen, Self::UnderReview],
            Self::UnderReview => &[Self::Seen],
            Self::Settling => &[Self::Settled, Self::FailedPayout, Self::PayoutMismatch],
            Self::FailedPayout => &[Self::Settling],
            Self::Settled | Self::PayoutMismatch | Self::Expired => &[],
        }
    }

    pub fn can_become(self, next: Self) -> bool {
        self.next().contains(&next)
    }

    /// Whether the payer may still be asked to pay. The time must allow it too:
    /// [`ChainParams::takes_payment_at`](crate::params::ChainParams::takes_payment_at).
    pub const fn is_payable(self) -> bool {
        matches!(self, Self::Created | Self::Underpaid)
    }

    /// Whether an invoice in this state may be served. The time and the payments must allow it too:
    /// [`InvoiceHeights::accepts_proof_at`] and [`Decision::may_serve`].
    pub const fn is_servable(self) -> bool {
        match self {
            Self::Seen
            | Self::Confirmed
            | Self::Settling
            | Self::FailedPayout
            | Self::Settled
            | Self::PayoutMismatch => true,
            Self::Created | Self::Underpaid | Self::UnderReview | Self::Expired => false,
        }
    }

    /// Whether the invoice counts for the most that its merchant may have open. `decided` is the last
    /// block up to which payments were read and applied, `None` before the first one.
    pub fn counts_for_cap(self, heights: &InvoiceHeights, decided: Option<u32>) -> bool {
        match self {
            Self::Created | Self::Underpaid | Self::Seen => true,
            Self::UnderReview => !decided.is_some_and(|at| heights.scan_passed_lifetime(at)),
            Self::Confirmed
            | Self::Settling
            | Self::FailedPayout
            | Self::Settled
            | Self::PayoutMismatch
            | Self::Expired => false,
        }
    }

    /// Whether the payments of the invoice are still read again. `decided` as in
    /// [`State::counts_for_cap`].
    pub fn is_watched(
        self,
        params: &ChainParams,
        heights: &InvoiceHeights,
        decided: Option<u32>,
    ) -> bool {
        match self {
            Self::Created | Self::Underpaid | Self::Seen | Self::Confirmed => true,
            Self::UnderReview => {
                !decided.is_some_and(|at| params.scan_passed_depth_after_lifetime(heights, at))
            }
            Self::Settling
            | Self::FailedPayout
            | Self::Settled
            | Self::PayoutMismatch
            | Self::Expired => false,
        }
    }

    /// The state that the contract's answer gives a SETTLING invoice. `None`: the contract holds
    /// nothing yet, so the invoice stays where it is and the caller sends or waits.
    pub const fn after_payout_answer(answer: PayoutState) -> Option<Self> {
        match answer {
            PayoutState::NotPaid => None,
            PayoutState::PaidAsAsked => Some(Self::Settled),
            PayoutState::PaidOtherwise => Some(Self::PayoutMismatch),
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Where the transaction of a payment stands, as the chain source answered.
///
/// | | the scan has not passed E | the scan passed E |
/// |---|---|---|
/// | `Mined` | counts when in time | counts when in time, is late otherwise |
/// | `Mempool` | counts | dropped: a block that takes it now is late |
/// | `NotOnChain` | does not count, and may still be mined | dropped |
/// | `Gone` | dropped | dropped |
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// In the block at this height of the main chain.
    Mined(u32),
    /// Known, and in no block.
    Mempool,
    /// Known, and only in a block that is not on the main chain. It says nothing of the mempool.
    NotOnChain,
    /// The source does not know the transaction any more.
    Gone,
}

impl Place {
    /// Whether a payment in this place is in time and deep enough for its payout to be queued, when
    /// `scanned` is the last block read and `tip` the chain tip.
    pub fn is_deep(
        self,
        params: &ChainParams,
        heights: &InvoiceHeights,
        scanned: Option<u32>,
        tip: Option<u32>,
    ) -> bool {
        match (self, tip) {
            (Self::Mined(at), Some(tip)) => {
                heights.mined_in_time(at) && params.is_deep_in_the_scan(at, tip, scanned)
            }
            _ => false,
        }
    }
}

/// What one transaction pays to an invoice: the sum of its outputs that carry the invoice's memo to
/// the merchant's receiver.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Paid {
    pub value_zat: NonZeroU64,
    pub place: Place,
    /// Whether an answer placed it in a block of the main chain at any time.
    pub seen_mined: bool,
    /// [`Facts::decided`] when the payment was first read.
    pub first_seen: Option<u32>,
}

impl Paid {
    /// Whether the payment is one that was found. One that was first read after the scan passed E is
    /// not, until it is mined.
    pub fn is_found(&self, heights: &InvoiceHeights) -> bool {
        let after_deadline = |at| heights.scan_passed_deadline(at);
        matches!(self.place, Place::Mined(_))
            || self.seen_mined
            || !self.first_seen.is_some_and(after_deadline)
    }
}

/// Everything the state of an unpaid-out invoice depends on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Facts<'a> {
    pub amount_zat: u64,
    pub heights: InvoiceHeights,
    /// The block up to which every payment was read and applied. "The scan passed E", or L, is asked
    /// of this height alone. `None` before the first one: nothing is closed then.
    pub decided: Option<u32>,
    /// The last block the wallet read. Only the depth of a payment is asked of it.
    pub scanned: Option<u32>,
    /// The chain tip as the source reported it last.
    pub tip: Option<u32>,
    /// One entry for each transaction.
    pub payments: &'a [Paid],
    /// The stored reason, only while the invoice is UNDER_REVIEW.
    pub last_reason: Option<ReviewReason>,
}

/// What the facts say, whatever state the invoice is in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// No payment was found, and the scan has not passed L.
    Nothing,
    Underpaid,
    Seen,
    Confirmed,
    UnderReview(ReviewReason),
    Expired,
    /// A payment was found that does not count, and no reason for a review is true yet.
    Unchanged,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decision {
    pub view: View,
    /// Whether the payment is enough to serve the request now (section 2.4). Whether the proof is
    /// still accepted and the invoice was not served before are other questions.
    pub may_serve: bool,
    /// Which of [`Facts::payments`] is the first of those that are enough, when it may be served.
    pub served_by: Option<usize>,
    /// The sum of the payments that count.
    pub received_zat: u64,
}

/// The payments of one invoice add up to more than the program can hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("the payments of an invoice add up to more than a number can hold")]
pub struct SumTooLarge;

/// Decides section 3 of the spec for one invoice. It compares no height of its own.
pub fn decide(params: &ChainParams, facts: &Facts<'_>) -> Result<Decision, SumTooLarge> {
    let heights = &facts.heights;
    let passed_deadline = facts
        .decided
        .is_some_and(|at| heights.scan_passed_deadline(at));
    let passed_lifetime = facts
        .decided
        .is_some_and(|at| heights.scan_passed_lifetime(at));
    let found = || facts.payments.iter().filter(|p| p.is_found(heights));
    let sum_of = |wanted: &dyn Fn(Place) -> bool| {
        found()
            .filter(|p| wanted(p.place))
            .try_fold(0u64, |sum, p| sum.checked_add(p.value_zat.get()))
            .ok_or(SumTooLarge)
    };

    let counts = |place| match place {
        Place::Mined(at) => heights.mined_in_time(at),
        Place::Mempool => !passed_deadline,
        Place::NotOnChain | Place::Gone => false,
    };
    let deep = |place: Place| place.is_deep(params, heights, facts.scanned, facts.tip);
    let serves = |place| match place {
        Place::Mempool => {
            counts(place)
                && facts
                    .tip
                    .is_some_and(|tip| heights.serves_from_mempool_at(tip))
        }
        _ => counts(place),
    };
    let dropped = |place| match place {
        Place::Mined(_) => false,
        Place::Mempool | Place::NotOnChain => passed_deadline,
        Place::Gone => true,
    };

    // All of them first: when this sum fits, every other one does.
    sum_of(&|_| true)?;
    let reaches = |sum: u64| sum >= facts.amount_zat;
    let received_zat = sum_of(&counts)?;
    let on_chain_zat = sum_of(&|place| matches!(place, Place::Mined(_)))?;

    let view = if found().next().is_none() {
        if passed_lifetime {
            View::Expired
        } else {
            View::Nothing
        }
    } else if reaches(received_zat) {
        if reaches(sum_of(&deep)?) {
            View::Confirmed
        } else {
            View::Seen
        }
    } else if passed_deadline && reaches(on_chain_zat) {
        View::UnderReview(ReviewReason::Late)
    } else if found().any(|p| dropped(p.place)) {
        View::UnderReview(ReviewReason::Dropped)
    } else if passed_deadline {
        // Every payment is mined here, and together they are under the amount.
        View::UnderReview(ReviewReason::Underpaid)
    } else if let Some(reason) = facts.last_reason {
        View::UnderReview(reason)
    } else if found().all(|p| counts(p.place)) {
        View::Underpaid
    } else {
        View::Unchanged
    };
    let may_serve = found().next().is_some() && reaches(sum_of(&serves)?);
    let first = || {
        let mut payments = facts.payments.iter();
        payments.position(|p| p.is_found(heights) && serves(p.place))
    };
    Ok(Decision {
        view,
        may_serve,
        served_by: may_serve.then(first).flatten(),
        received_zat,
    })
}
