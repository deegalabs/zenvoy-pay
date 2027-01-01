//! A Zcash transaction that pays a shop, and a server that has it.

// Each test binary uses a part of this file.
#![allow(dead_code)]

#[path = "../../../zcash-watch/tests/support/mod.rs"]
pub mod support;

use support::{key, memo, TestTransaction, Transfer, HEIGHT};
use zcash_watch::{Address, ChainSource, Found, Place, SourceError};

/// The block of the transaction is 3 deep, which is what the service waits for.
pub const TIP: u32 = HEIGHT + 2;
pub const NONCE: &str = "-Abc_123";

/// A server that gives the same two answers to everybody.
pub struct Server {
    pub transaction: Result<Option<Found>, SourceError>,
    pub tip: Result<u32, SourceError>,
}

impl ChainSource for Server {
    async fn tip(&self) -> Result<u32, SourceError> {
        self.tip.clone()
    }

    async fn transaction(&self, _: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        self.transaction.clone()
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        Err(SourceError::Unavailable)
    }
}

pub fn shop() -> Address {
    key(1).address(5).unwrap()
}

pub fn to(owner: u8, position: u32, value_zat: u64, text: &str) -> Transfer {
    Transfer {
        owner,
        sender: None,
        receiver: key(owner).address(position).unwrap().receiver,
        value_zat,
        memo: memo(text),
    }
}

pub fn pays(nonce: &str) -> String {
    format!("x402:v1:nonce={nonce}")
}

pub fn at(made: &TestTransaction, place: Place) -> Server {
    let bytes = made.bytes.clone();
    Server {
        transaction: Ok(Some(Found { bytes, place })),
        tip: Ok(TIP),
    }
}
