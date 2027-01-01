//! Reads Zcash testnet payments for the facilitator with viewing keys only.
//!
//! Two things answer questions about the chain, and they are kept apart:
//!
//! - a [`ChainSource`] is a server asked about the chain: its tip, one transaction, its mempool.
//!   [`Lightwalletd`] is the one client that implements it over the network;
//! - a [`WalletScan`] is the wallet database of this host, which says how far it has scanned and
//!   which transactions pay one of its accounts. It gives a transaction id and a height and nothing
//!   else: what a transaction pays is read from its bytes by [`read_payment`], with the viewing key
//!   of one account.
//!
//! Both facts of a wallet (the scanned height, a detected transaction) come from the blocks it was
//! given to scan. [`sync_step`] asks a server for them ([`BlockFeed`]), checks them ([`check`]) and
//! scans them. That shows that they are consistent, not that they are the main chain: nothing here
//! compares two servers.
//!
//! No spending key or seed is read, held or derived here. The wallet database holds the viewing
//! keys in clear text, so its file is created for its owner alone and refused when anyone else can
//! read it.

mod accounts;
mod blocks;
mod keys;
mod lightwalletd;
mod payment;
mod source;
mod sync;
mod wallet;

pub use accounts::{import_accounts, BirthdaySource, ImportError, MIN_DEPTH};
pub use blocks::{
    check, BlockError, BlockFeed, CheckedBlocks, Flaw, Prior, HASH_BYTES, MAX_BLOCKS, MAX_BYTES,
    MAX_REWIND,
};
pub use keys::{
    load as load_viewing_key, load_incoming as load_incoming_key, Address, IncomingKey, KeyError,
    ViewingKey, RECEIVER_BYTES,
};
pub use lightwalletd::Lightwalletd;
pub use payment::{read_incoming, read_payment, Output, Payment, PaymentError, MEMO_BYTES};
pub use source::{found, tip_height, ChainSource, Found, Place, SourceError, TXID_BYTES};
pub use sync::{next_size, sync_step, Progress, SyncCause, SyncError};
pub use wallet::{AccountKeys, Detected, Wallet, WalletError, WalletScan, FILE as WALLET_FILE};
