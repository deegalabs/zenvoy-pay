//! Payee, amount and chain id of this adapter. Each one can only hold a valid value.

use std::fmt;
use std::str::FromStr;

use pay_core::params::{LOCAL_CHAIN_ID, TESTNET};

use crate::hash::keccak256;

/// An account or a contract on the chain. Printed with the EIP-55 checksum.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Address([u8; 20]);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum AddressError {
    #[error("an address is 0x and 40 hexadecimal digits")]
    Format,
    #[error("the address checksum does not match; one of its characters is wrong")]
    Checksum,
    #[error("the zero address belongs to nobody")]
    Zero,
}

impl Address {
    /// `None` for the zero address: a payout to it is lost.
    pub fn from_bytes(bytes: [u8; 20]) -> Option<Self> {
        (bytes != [0; 20]).then_some(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }

    fn checksummed(&self) -> String {
        let mut text = hex::encode(self.0);
        let hash = hex::encode(keccak256(text.as_bytes()));
        // A letter is upper case where the hash of the lower-case text has a digit of 8 or more.
        let upper: Vec<bool> = hash.bytes().map(|digit| digit >= b'8').collect();
        text = text
            .chars()
            .zip(upper)
            .map(|(c, up)| if up { c.to_ascii_uppercase() } else { c })
            .collect();
        format!("0x{text}")
    }
}

impl fmt::Display for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.checksummed())
    }
}

impl fmt::Debug for Address {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

impl FromStr for Address {
    type Err = AddressError;

    /// Text in one case has no checksum and is accepted; mixed case must match its checksum.
    fn from_str(text: &str) -> Result<Self, AddressError> {
        let digits = text.strip_prefix("0x").ok_or(AddressError::Format)?;
        let mut bytes = [0; 20];
        hex::decode_to_slice(digits, &mut bytes).map_err(|_| AddressError::Format)?;
        let address = Self::from_bytes(bytes).ok_or(AddressError::Zero)?;
        let lower = digits.bytes().any(|b| b.is_ascii_lowercase());
        let upper = digits.bytes().any(|b| b.is_ascii_uppercase());
        if lower && upper && address.checksummed() != text {
            return Err(AddressError::Checksum);
        }
        Ok(address)
    }
}

/// An amount in the token's smallest unit. Never zero: the contract refuses a zero payout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TokenAmount(u128);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("an amount is a whole number of the token's smallest unit, above zero, in decimal digits")]
pub struct AmountError;

impl TokenAmount {
    pub fn new(units: u128) -> Option<Self> {
        (units != 0).then_some(Self(units))
    }

    pub fn units(self) -> u128 {
        self.0
    }
}

impl fmt::Display for TokenAmount {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for TokenAmount {
    type Err = AmountError;

    fn from_str(text: &str) -> Result<Self, AmountError> {
        // `parse` alone also accepts a plus sign and leading zeros; one amount has one text.
        if text.starts_with('0') || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(AmountError);
        }
        text.parse().ok().and_then(Self::new).ok_or(AmountError)
    }
}

/// A chain this adapter may sign for: the settlement testnet, or a local development node.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChainId(u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("chain id {0} is not one this service may use")]
pub struct ChainNotAllowed(pub u64);

impl ChainId {
    pub fn new(id: u64) -> Result<Self, ChainNotAllowed> {
        if id == TESTNET.settlement.chain_id || id == LOCAL_CHAIN_ID {
            Ok(Self(id))
        } else {
            Err(ChainNotAllowed(id))
        }
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ChainId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The examples of EIP-55.
    #[test]
    fn addresses_print_the_checksum_of_eip_55() {
        for text in [
            "0x52908400098527886E0F7030069857D2E4169EE7",
            "0x8617E340B3D01FA5F11F306F4090FD50E238070D",
            "0xde709f2102306220921060314715629080e2fb77",
            "0x27b1fdb04752bbc536007a920d24acb045561c26",
            "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed",
            "0xfB6916095ca1df60bB79Ce92cE3Ea74c37c5d359",
            "0xdbF03B407c01E7cD3CBea99509d93f8DDDC8C6FB",
            "0xD1220A0cf47c7B9Be7A2E6BA89F429762e7b9aDb",
        ] {
            let address: Address = text.parse().unwrap();
            assert_eq!(address.to_string(), text);
            assert_eq!(format!("{address:?}"), text);
            let lower: Address = text.to_lowercase().parse().unwrap();
            assert_eq!(lower, address);
        }
    }

    #[test]
    fn an_address_with_a_wrong_character_or_shape_is_refused() {
        let good = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed";
        let typo = good.replace("5aAeb6", "5aAeb7");
        assert_eq!(typo.parse::<Address>(), Err(AddressError::Checksum));
        for bad in [
            "",
            "0x",
            &good[2..],
            &good[..41],
            &format!("{good}00"),
            &format!(" {good}"),
            &format!("{good}\n"),
            &good.replace("0x", "0X"),
            &good.replace('5', "g"),
        ] {
            assert_eq!(bad.parse::<Address>(), Err(AddressError::Format), "{bad:?}");
        }
        let zero = format!("0x{}", "0".repeat(40));
        assert_eq!(zero.parse::<Address>(), Err(AddressError::Zero));
    }

    #[test]
    fn amounts_are_plain_decimal_digits_above_zero() {
        let max = u128::MAX.to_string();
        for good in ["1", "2500000000000000000", max.as_str()] {
            assert_eq!(good.parse::<TokenAmount>().unwrap().to_string(), good);
        }
        let over = "340282366920938463463374607431768211456";
        for bad in ["", "0", "-1", "+1", "1.5", "1e18", " 1", "0x10", over] {
            assert_eq!(bad.parse::<TokenAmount>(), Err(AmountError), "{bad:?}");
        }
        assert_eq!(TokenAmount::new(0), None);
    }

    #[test]
    fn only_the_testnet_and_a_local_node_are_allowed() {
        for id in [97, 31337] {
            assert_eq!(ChainId::new(id).unwrap().get(), id);
        }
        for id in [0, 1, 56, 204, 5611, 11_155_111, 31338, u64::MAX] {
            assert_eq!(ChainId::new(id), Err(ChainNotAllowed(id)));
        }
    }
}
