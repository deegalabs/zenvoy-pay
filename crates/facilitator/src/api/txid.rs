//! The id of a transaction as a body has it, and as the rows and the chain source have it.
//!
//! A body has the text that wallets and explorers show, which is the 32 bytes in reverse order. This
//! is the only place that turns one into the other.

use merchant_client::api::Txid;
use zcash_watch::TXID_BYTES;

/// `None` for a text that is no id. A [`Txid`] holds none.
pub(super) fn stored(wire: &Txid) -> Option<[u8; TXID_BYTES]> {
    let mut bytes = [0; TXID_BYTES];
    hex::decode_to_slice(wire.as_str(), &mut bytes).ok()?;
    bytes.reverse();
    Some(bytes)
}

/// `None` is not possible: 32 bytes in hex are always an id.
pub(super) fn wire(stored: &[u8; TXID_BYTES]) -> Option<Txid> {
    let mut bytes = *stored;
    bytes.reverse();
    hex::encode(bytes).try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The one transaction of the first block of Zcash: the id that explorers show, and the bytes of
    /// it, which the header of that block holds as the root of its transactions.
    const SHOWN: &str = "c4eaa58879081de3c24a7b117ed2b28300e7ec4c4c1dff1d3f1268b7857a4ddb";
    const BYTES: &str = "db4d7a85b768123f1dff1d4c4cece70083b2d27e117b4ac2e31d087988a5eac4";

    #[test]
    fn a_transaction_id_is_stored_in_the_reverse_order_of_its_text() {
        let shown: Txid = SHOWN.to_owned().try_into().unwrap();
        let bytes: [u8; TXID_BYTES] = hex::decode(BYTES).unwrap().try_into().unwrap();
        assert_eq!(stored(&shown), Some(bytes));
        assert_eq!(wire(&bytes), Some(shown));
        // As the library that reads the transactions shows it.
        let library = zcash_protocol::TxId::from_bytes(bytes);
        assert_eq!(library.to_string(), SHOWN);
    }
}
