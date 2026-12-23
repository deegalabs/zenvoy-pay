//! The states of an invoice (`spec/v1.md` section 3).
//!
//! `spec/vectors/states.json` holds the same table for other implementations. `crates/core/tests/invoice.rs`
//! fails when the states, next states, payable marks or review reasons differ between this file, the vectors
//! and the text.

use std::fmt;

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
