//! The states of an invoice (`spec/v1.md` section 3).
//!
//! The pay page reads the same table from `spec/vectors/states.json`; `crates/core/tests/invoice.rs`
//! fails when this file, the vectors and the text differ.

use std::fmt;

use crate::settlement::PayoutState;

/// Where an invoice stands. "Served" is not a state: it is a mark of its own on the invoice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Created,
    Underpaid,
    Seen,
    Confirmed,
    UnderReview,
    Settling,
    FailedPayout,
    Settled,
    PayoutMismatch,
    Expired,
}

impl State {
    pub const ALL: &[Self] = &[
        Self::Created,
        Self::Underpaid,
        Self::Seen,
        Self::Confirmed,
        Self::UnderReview,
        Self::Settling,
        Self::FailedPayout,
        Self::Settled,
        Self::PayoutMismatch,
        Self::Expired,
    ];

    /// The text a database stores and the page receives.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Created => "CREATED",
            Self::Underpaid => "UNDERPAID",
            Self::Seen => "SEEN",
            Self::Confirmed => "CONFIRMED",
            Self::UnderReview => "UNDER_REVIEW",
            Self::Settling => "SETTLING",
            Self::FailedPayout => "FAILED_PAYOUT",
            Self::Settled => "SETTLED",
            Self::PayoutMismatch => "PAYOUT_MISMATCH",
            Self::Expired => "EXPIRED",
        }
    }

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

/// Why an invoice is UNDER_REVIEW.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewReason {
    Dropped,
    Late,
    Underpaid,
}

impl ReviewReason {
    pub const ALL: &[Self] = &[Self::Dropped, Self::Late, Self::Underpaid];

    /// The text a database stores and the page receives.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Dropped => "dropped",
            Self::Late => "late",
            Self::Underpaid => "underpaid",
        }
    }
}
