//! The facilitator: invoices, their merchants, the database that holds them, and the API that
//! merchants call.
//!
//! The binary is `main.rs`. What the service does with invoices is here, so that the tests call what
//! runs. [`serve`] puts the parts of the running service together.

mod accepted;
pub mod accounts;
pub mod api;
pub mod clock_reset;
pub mod db;
pub mod invoice;
pub mod lookup;
pub mod merchant;
pub mod payout;
pub mod registration;
pub mod restore;
pub mod serve;
pub mod sync;
pub mod verify;
pub mod watch;
