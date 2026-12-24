//! The facilitator: invoices, their merchants and the database that holds them.
//!
//! The binary is `main.rs`. What the service does with invoices is here, so that the tests call what
//! runs; no command of the binary uses it yet.

pub mod db;
pub mod invoice;
pub mod merchant;
pub mod sync;
pub mod verify;
pub mod watch;
