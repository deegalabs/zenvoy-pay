//! What a transaction pays to one account, read from the bytes a server returned.

use std::collections::HashMap;

use zcash_client_backend::{decrypt_transaction, TransferType};
use zcash_primitives::transaction::Transaction;
use zcash_protocol::consensus::{BlockHeight, BranchId, TEST_NETWORK};

use crate::keys::{ViewingKey, RECEIVER_BYTES};
use crate::source::{Found, Place, TXID_BYTES};

/// The length of the memo of a shielded output.
pub const MEMO_BYTES: usize = 512;

/// One output of a transaction that pays the account.
#[derive(Clone, PartialEq, Eq)]
pub struct Output {
    /// The position of the output in its transaction.
    pub index: u32,
    /// The receiver the output was made for.
    pub receiver: [u8; RECEIVER_BYTES],
    pub value_zat: u64,
    /// The memo as the payer wrote it, all of it.
    pub memo: Box<[u8; MEMO_BYTES]>,
}

impl std::fmt::Debug for Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // A memo and a receiver say who paid whom.
        f.debug_struct("Output")
            .field("index", &self.index)
            .field("value_zat", &self.value_zat)
            .finish_non_exhaustive()
    }
}

/// What one transaction pays to one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payment {
    pub txid: [u8; TXID_BYTES],
    /// Where the server placed the transaction.
    pub place: Place,
    /// The outputs to the account in the pool payments are made in, in the order of the
    /// transaction.
    pub outputs: Vec<Output>,
    /// How many outputs to the account the transaction has in other shielded pools. They are
    /// reported and never counted as a payment.
    pub elsewhere: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PaymentError {
    #[error("the bytes are not one transaction")]
    NotATransaction,
    #[error("the bytes are a transaction with another id than the one asked for")]
    OtherTransaction,
}

/// Reads what the transaction `txid` pays to the account of `key`.
///
/// `found` is what a server returned for that id. Its id is computed from the bytes and compared
/// first: nothing is read from a transaction that is not the one asked for. Nothing is stored, the
/// memo included. `tip` is the height of the chain, for a transaction that is not in a block yet.
pub fn read_payment(
    key: &ViewingKey,
    txid: &[u8; TXID_BYTES],
    found: &Found,
    tip: u32,
) -> Result<Payment, PaymentError> {
    let mined = match found.place {
        Place::Mined(height) => Some(BlockHeight::from_u32(height)),
        Place::Mempool | Place::NotOnChain => None,
    };
    let tip = BlockHeight::from_u32(tip);
    // The rules of the block it is in, or of the next block for one that is in none.
    let rules = BranchId::for_height(&TEST_NETWORK, mined.unwrap_or(tip + 1));
    let mut rest = &found.bytes[..];
    let transaction =
        Transaction::read(&mut rest, rules).map_err(|_| PaymentError::NotATransaction)?;
    if !rest.is_empty() {
        return Err(PaymentError::NotATransaction);
    }
    if transaction.txid().as_ref() != txid {
        return Err(PaymentError::OtherTransaction);
    }

    // The library keys its result by an account id of the caller; there is one account here.
    let keys = HashMap::from([((), key.inner().clone())]);
    let opened = decrypt_transaction(&TEST_NETWORK, mined, Some(tip), &transaction, &keys);
    let incoming = |kind: TransferType| kind == TransferType::Incoming;
    let mut outputs = Vec::new();
    for output in opened.ironwood_outputs() {
        if !incoming(output.transfer_type()) {
            continue;
        }
        let (note, _) = output.note();
        let index = u32::try_from(output.index()).map_err(|_| PaymentError::NotATransaction)?;
        outputs.push(Output {
            index,
            receiver: note.recipient().to_raw_address_bytes(),
            value_zat: note.value().inner(),
            memo: Box::new(*output.memo().as_array()),
        });
    }
    outputs.sort_by_key(|output| output.index);
    let elsewhere = opened
        .orchard_outputs()
        .iter()
        .filter(|output| incoming(output.transfer_type()))
        .count()
        + opened
            .sapling_outputs()
            .iter()
            .filter(|output| incoming(output.transfer_type()))
            .count();
    Ok(Payment {
        txid: *txid,
        place: found.place,
        outputs,
        elsewhere,
    })
}
