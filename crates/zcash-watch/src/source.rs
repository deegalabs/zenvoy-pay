//! What a server is asked about the chain, and how its answers are read.

use std::future::Future;

use pay_core::tls::TlsProviderError;

/// A transaction id, in the byte order of the protocol.
pub const TXID_BYTES: usize = 32;

/// The largest transaction the consensus rules allow, in bytes.
pub const MAX_TRANSACTION_BYTES: usize = 2_000_000;

/// The height a server gives for a transaction it holds in its mempool.
const IN_MEMPOOL: u64 = 0;
/// The height a server gives for a transaction mined in a block that is not on its main chain.
const NOT_ON_CHAIN: u64 = u64::MAX;

/// Where a server says a transaction is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    /// In a block of the main chain, at this height.
    Mined(u32),
    /// Waiting in the server's mempool.
    Mempool,
    /// In a block that is not on the main chain.
    NotOnChain,
}

/// A transaction as a server returned it. The bytes are the server's word and nothing more:
/// [`crate::read_payment`] computes their id before it reads anything else from them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Found {
    pub bytes: Vec<u8>,
    pub place: Place,
}

/// Why a question to a chain server has no answer. It never names the server.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourceError {
    #[error(transparent)]
    Tls(#[from] TlsProviderError),
    #[error("the address of the chain server is not an https URL")]
    Url,
    #[error("the chain server did not answer in time")]
    Deadline,
    #[error("the chain server could not be asked")]
    Unavailable,
    #[error("the chain server gave more than was asked or than one question takes")]
    TooMuch,
    #[error("the chain server gave an answer that cannot be true: {0}")]
    Answer(&'static str),
}

/// A server asked about the chain. Every call ends within the deadline its implementation was
/// given, with an answer or with an error.
pub trait ChainSource {
    /// The height of the last block of the server's main chain.
    fn tip(&self) -> impl Future<Output = Result<u32, SourceError>> + Send;

    /// The transaction with this id, or `None` when the server does not know it.
    fn transaction(
        &self,
        txid: &[u8; TXID_BYTES],
    ) -> impl Future<Output = Result<Option<Found>, SourceError>> + Send;

    /// The ids of the transactions in the server's mempool.
    fn mempool(&self) -> impl Future<Output = Result<Vec<[u8; TXID_BYTES]>, SourceError>> + Send;
}

/// The tip height a server gave, as a height of this chain. A height that does not fit 32 bits is
/// refused before anything is derived from it.
pub fn tip_height(raw: u64) -> Result<u32, SourceError> {
    match u32::try_from(raw) {
        Ok(0) | Err(_) => Err(SourceError::Answer("tip height")),
        Ok(height) => Ok(height),
    }
}

/// One transaction answer, read against the tip the same server gave after it. A server that
/// places a transaction in a block above its own tip is not believed.
pub fn found(bytes: Vec<u8>, raw_height: u64, tip: u32) -> Result<Found, SourceError> {
    if bytes.is_empty() {
        return Err(SourceError::Answer("empty transaction"));
    }
    if bytes.len() > MAX_TRANSACTION_BYTES {
        return Err(SourceError::Answer("transaction size"));
    }
    let place = match raw_height {
        IN_MEMPOOL => Place::Mempool,
        NOT_ON_CHAIN => Place::NotOnChain,
        raw => match u32::try_from(raw) {
            Ok(height) if height <= tip => Place::Mined(height),
            Ok(_) => return Err(SourceError::Answer("mined above the tip")),
            Err(_) => return Err(SourceError::Answer("mined height")),
        },
    };
    Ok(Found { bytes, place })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tip_is_a_height_of_32_bits_above_zero() {
        assert_eq!(tip_height(1), Ok(1));
        assert_eq!(tip_height(u64::from(u32::MAX)), Ok(u32::MAX));
        for raw in [0, u64::from(u32::MAX) + 1, 1 << 32 | 7, u64::MAX] {
            assert_eq!(tip_height(raw), Err(SourceError::Answer("tip height")));
        }
    }

    /// Each answer a server can give for one transaction, and what is made of it.
    #[test]
    fn each_answer_of_a_server_is_read_or_refused() {
        let tip = 100;
        let bytes = || vec![1u8, 2, 3];
        let at = |place| {
            Ok(Found {
                bytes: bytes(),
                place,
            })
        };
        let table: [(u64, Result<Found, SourceError>); 9] = [
            (0, at(Place::Mempool)),
            (u64::MAX, at(Place::NotOnChain)),
            (1, at(Place::Mined(1))),
            (99, at(Place::Mined(99))),
            (100, at(Place::Mined(100))),
            (101, Err(SourceError::Answer("mined above the tip"))),
            (
                u64::from(u32::MAX),
                Err(SourceError::Answer("mined above the tip")),
            ),
            // The low 32 bits of these are heights at or below the tip.
            ((1 << 32) | 5, Err(SourceError::Answer("mined height"))),
            (u64::MAX - 1, Err(SourceError::Answer("mined height"))),
        ];
        for (raw, expected) in table {
            assert_eq!(found(bytes(), raw, tip), expected, "{raw}");
        }
        assert_eq!(
            found(Vec::new(), 5, tip),
            Err(SourceError::Answer("empty transaction"))
        );
        assert_eq!(
            found(vec![0; MAX_TRANSACTION_BYTES + 1], 5, tip),
            Err(SourceError::Answer("transaction size"))
        );
        assert!(found(vec![0; MAX_TRANSACTION_BYTES], 5, tip).is_ok());
    }
}
