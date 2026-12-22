//! ABI encoding of the few calls this adapter makes. Every argument is a static 32-byte word, so a
//! call is its selector followed by the words in order.

use crate::hash::keccak256;
use crate::types::{Address, ChainId, TokenAmount};

pub(crate) type Word = [u8; 32];
type Selector = [u8; 4];

/// `settle(bytes32,uint256,address,uint256)`
const SETTLE: Selector = [0xe3, 0xf0, 0x48, 0xc9];
/// `paymentOf(bytes32)`
const PAYMENT_OF: Selector = [0xf2, 0x5a, 0x0a, 0x89];
/// `owner()`
pub(crate) const OWNER: Selector = [0x8d, 0xa5, 0xcb, 0x5b];
/// `settler()`
pub(crate) const SETTLER: Selector = [0xab, 0x22, 0x1a, 0x76];

/// `ERC20InsufficientBalance(address,uint256,uint256)` of ERC-6093: an error of the token. In a payout
/// the tokens leave the contract, so it is the contract that holds too few.
pub(crate) const INSUFFICIENT_BALANCE: Selector = [0xe4, 0x50, 0xd3, 0x8c];

/// What one payout asks of the contract.
pub(crate) fn settle(
    nonce_hash: &Word,
    chain: ChainId,
    merchant: &Address,
    amount: TokenAmount,
) -> Vec<u8> {
    let words = [
        *nonce_hash,
        uint(chain.get().into()),
        address(merchant),
        uint(amount.units()),
    ];
    [SETTLE.as_slice(), words.concat().as_slice()].concat()
}

pub(crate) fn payment_of(invoice_key: &Word) -> Vec<u8> {
    [PAYMENT_OF.as_slice(), invoice_key].concat()
}

/// `invoiceKey` of the contract: what it files a payout under.
pub(crate) fn invoice_key(nonce_hash: &Word, chain: ChainId) -> Word {
    keccak256(&[*nonce_hash, uint(chain.get().into())].concat())
}

/// `paymentHash` of the contract: what it stores for a paid invoice.
pub(crate) fn payment_hash(merchant: &Address, amount: TokenAmount) -> Word {
    keccak256(&[address(merchant), uint(amount.units())].concat())
}

/// The one word a view call returned. `None` for any other length.
pub(crate) fn word(returned: &[u8]) -> Option<Word> {
    returned.try_into().ok()
}

/// An address read from a returned word. `None` when it is zero or does not fit.
pub(crate) fn word_address(word: &Word) -> Option<Address> {
    let (padding, bytes) = word.split_at(12);
    if padding.iter().any(|b| *b != 0) {
        return None;
    }
    Address::from_bytes(bytes.try_into().ok()?)
}

/// The contract's name for a revert, from the first four bytes of its data.
pub(crate) fn revert_name(selector: Selector) -> Option<&'static str> {
    REVERTS
        .iter()
        .find(|(known, _)| *known == selector)
        .map(|(_, name)| *name)
}

/// The errors of the contract that `settle` can revert with. The token has its own; only
/// [`INSUFFICIENT_BALANCE`] is known here.
const REVERTS: &[(Selector, &str)] = &[
    ([0xf6, 0x04, 0xcf, 0xe7], "NotSettler"),
    ([0xbd, 0x40, 0x7d, 0xda], "WrongChain"),
    ([0xb1, 0x96, 0xa4, 0x4a], "AlreadySettled"),
    ([0x7e, 0xfc, 0xc6, 0xfa], "UnknownMerchant"),
    ([0x1f, 0x2a, 0x20, 0x05], "ZeroAmount"),
    ([0x3e, 0x81, 0x41, 0x27], "DailyCapExceeded"),
    ([0xd9, 0x3c, 0x06, 0x65], "EnforcedPause"),
    ([0x52, 0x74, 0xaf, 0xe7], "SafeERC20FailedOperation"),
];

fn uint(value: u128) -> Word {
    let mut word = [0; 32];
    word[16..].copy_from_slice(&value.to_be_bytes());
    word
}

fn address(value: &Address) -> Word {
    let mut word = [0; 32];
    word[12..].copy_from_slice(value.as_bytes());
    word
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    const MERCHANT: &str = "0x70997970C51812dc3A010C7d01b50e0d17dc79C8";

    fn chain(id: u64) -> ChainId {
        ChainId::new(id).unwrap()
    }

    /// `cast calldata 'settle(bytes32,uint256,address,uint256)' ...` of Foundry v1.11.0, with
    /// `cast keccak nonce-1` as the nonce hash. The third has the largest amount this crate holds.
    #[test]
    fn settle_encodes_as_cast_does() {
        let nonce_hash = keccak256(b"nonce-1");
        let most = format!("0x{}", "ff".repeat(20));
        for (hash, id, merchant, amount, expected) in [
            (
                nonce_hash,
                97,
                MERCHANT,
                1,
                "9c6230254ac733f54ec47298f0a5ddaf93dc9efe6e05fb726dcb6faf10ddece2\
                 0000000000000000000000000000000000000000000000000000000000000061\
                 00000000000000000000000070997970c51812dc3a010c7d01b50e0d17dc79c8\
                 0000000000000000000000000000000000000000000000000000000000000001",
            ),
            (
                nonce_hash,
                31337,
                MERCHANT,
                2_500_000_000_000_000_000,
                "9c6230254ac733f54ec47298f0a5ddaf93dc9efe6e05fb726dcb6faf10ddece2\
                 0000000000000000000000000000000000000000000000000000000000007a69\
                 00000000000000000000000070997970c51812dc3a010c7d01b50e0d17dc79c8\
                 00000000000000000000000000000000000000000000000022b1c8c1227a0000",
            ),
            (
                [0xff; 32],
                97,
                most.as_str(),
                u128::MAX,
                "ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff\
                 0000000000000000000000000000000000000000000000000000000000000061\
                 000000000000000000000000ffffffffffffffffffffffffffffffffffffffff\
                 00000000000000000000000000000000ffffffffffffffffffffffffffffffff",
            ),
        ] {
            let amount = TokenAmount::new(amount).unwrap();
            let data = settle(&hash, chain(id), &merchant.parse().unwrap(), amount);
            assert_eq!(hex::encode(data), format!("e3f048c9{expected}"));
        }
    }

    /// `cast abi-encode` piped to `cast keccak`, for the same nonce, merchant and amount.
    #[test]
    fn the_contract_keys_are_the_ones_cast_gives() {
        let key = invoice_key(&keccak256(b"nonce-1"), chain(97));
        let hash = payment_hash(&MERCHANT.parse().unwrap(), TokenAmount::new(1).unwrap());
        assert_eq!(
            hex::encode(key),
            "8e5ab613a1a8eb0ee76cb61c828d361c56e9a2736c5cba37ae00f2d2a552bc86"
        );
        assert_eq!(
            hex::encode(hash),
            "3c8e904cdb19937d60d41c8d984b1a8803ad6e0891b4f9e032dcec2a22c2c7f5"
        );
        assert_eq!(payment_of(&key), [PAYMENT_OF.as_slice(), &key].concat());
    }

    /// The entries of `kind` in the committed ABI.
    fn abi_entries(kind: &str) -> Vec<Value> {
        let abi: Vec<Value> =
            serde_json::from_str(include_str!("../../../spec/abi/Settlement.json")).unwrap();
        abi.into_iter().filter(|e| e["type"] == kind).collect()
    }

    /// `field` of every input of an ABI entry, in order.
    fn inputs<'a>(entry: &'a Value, field: &str) -> Vec<&'a str> {
        let inputs = entry["inputs"].as_array().unwrap().iter();
        inputs.map(|i| i[field].as_str().unwrap()).collect()
    }

    /// Selector and name of every entry of `kind` in the committed ABI.
    fn abi_selectors(kind: &str) -> Vec<(Selector, String)> {
        let entries = abi_entries(kind).into_iter();
        entries
            .map(|entry| {
                let name = entry["name"].as_str().unwrap();
                let types = inputs(&entry, "type").join(",");
                let hash = keccak256(format!("{name}({types})").as_bytes());
                (hash[..4].try_into().unwrap(), name.to_owned())
            })
            .collect()
    }

    #[test]
    fn every_function_selector_is_in_the_committed_abi() {
        let functions = abi_selectors("function");
        for (selector, name) in [
            (SETTLE, "settle"),
            (PAYMENT_OF, "paymentOf"),
            (OWNER, "owner"),
            (SETTLER, "settler"),
        ] {
            assert!(functions.contains(&(selector, name.to_owned())), "{name}");
        }
    }

    /// Two arguments of `settle` are `uint256`: swapping them would leave its selector unchanged.
    #[test]
    fn settle_takes_its_arguments_in_the_order_of_the_committed_abi() {
        let functions = abi_entries("function");
        let settle = functions.iter().find(|f| f["name"] == "settle").unwrap();
        let expected = ["nonceHash", "invoiceChainId", "merchant", "amount"];
        assert_eq!(inputs(settle, "name"), expected);
    }

    /// A new error in the contract fails here until it is sorted into one of the two lists.
    #[test]
    fn every_error_of_the_committed_abi_is_named_or_never_raised_by_settle() {
        let not_raised_by_settle = [
            "ExpectedPause",
            "InvalidMerchant",
            "OwnableInvalidOwner",
            "OwnableUnauthorizedAccount",
            "OwnerRequired",
            "SettlerIsOwner",
            "ZeroAddress",
        ];
        let mut expected = abi_selectors("error");
        expected.retain(|(_, name)| !not_raised_by_settle.contains(&name.as_str()));
        let mut named: Vec<_> = REVERTS.iter().map(|(s, n)| (*s, (*n).to_owned())).collect();
        expected.sort();
        named.sort();
        assert_eq!(named, expected);
    }

    #[test]
    fn a_returned_word_must_be_whole_and_an_address_must_fit_it() {
        assert_eq!(word(&[]), None);
        assert_eq!(word(&[0; 31]), None);
        assert_eq!(word(&[0; 64]), None);
        let merchant: Address = MERCHANT.parse().unwrap();
        let mut value = address(&merchant);
        assert_eq!(word_address(&value), Some(merchant));
        value[11] = 1;
        assert_eq!(word_address(&value), None);
        assert_eq!(word_address(&[0; 32]), None);
    }

    #[test]
    fn a_revert_is_named_only_when_its_selector_is_known() {
        let known = [0xb1, 0x96, 0xa4, 0x4a];
        assert_eq!(revert_name(known), Some("AlreadySettled"));
        assert_eq!(revert_name([0; 4]), None);
    }
}
