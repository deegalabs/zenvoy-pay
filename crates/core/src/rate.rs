//! The payout rate (`spec/v1.md` section 2.6): fixed, with no price feed.
//!
//! This is the only place that turns zatoshis into units of the payout token.
//! `spec/vectors/rate.json` holds the same conversion for other implementations.

use std::fmt;
use std::str::FromStr;

/// Zatoshis in one ZEC.
pub const ZATOSHIS_PER_ZEC: u64 = 100_000_000;

/// No amount of ZEC is larger: 21 million ZEC.
pub const MAX_ZATOSHIS: u64 = 21_000_000 * ZATOSHIS_PER_ZEC;

/// How many of the smallest units of the payout token are paid for one ZEC. Its text is the decimal
/// number, which is what an invoice stores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rate {
    units_per_zec: u128,
}

/// Why an amount has no payout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RateError {
    #[error("the amount is zero")]
    ZeroAmount,
    #[error("the amount is more than all ZEC")]
    AmountTooLarge,
    #[error("the payout rounds down to nothing")]
    ZeroPayout,
    #[error("the payout does not fit the amount type")]
    PayoutTooLarge,
}

impl Rate {
    pub const fn per_zec(units: u128) -> Self {
        Self {
            units_per_zec: units,
        }
    }

    /// The payout for `zatoshis`, in the smallest units of the payout token, rounded down.
    pub const fn payout_units(self, zatoshis: u64) -> Result<u128, RateError> {
        if zatoshis == 0 {
            return Err(RateError::ZeroAmount);
        }
        if zatoshis > MAX_ZATOSHIS {
            return Err(RateError::AmountTooLarge);
        }
        let Some(product) = self.units_per_zec.checked_mul(zatoshis as u128) else {
            return Err(RateError::PayoutTooLarge);
        };
        let units = product / ZATOSHIS_PER_ZEC as u128;
        if units == 0 {
            return Err(RateError::ZeroPayout);
        }
        Ok(units)
    }
}

impl fmt::Display for Rate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.units_per_zec)
    }
}

impl FromStr for Rate {
    type Err = std::num::ParseIntError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        // `u128::from_str` also takes a plus sign and leading zeros; one rate has one text.
        let plain =
            text.bytes().all(|b| b.is_ascii_digit()) && (text == "0" || !text.starts_with('0'));
        let digits = if plain { text } else { "" };
        digits.parse().map(Self::per_zec)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_text_of_a_rate_gives_the_rate_back() {
        let rate = Rate::per_zec(50_000_000_000_000_000_000);
        assert_eq!(rate.to_string(), "50000000000000000000");
        assert_eq!(rate.to_string().parse(), Ok(rate));
        assert_eq!("0".parse(), Ok(Rate::per_zec(0)));
        for text in ["", "+5", "-5", "5.0", " 5", "0x5", "05", "00"] {
            assert!(text.parse::<Rate>().is_err(), "{text:?}");
        }
    }
}
