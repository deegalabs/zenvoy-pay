//! Starts the binary as an operator does.

#![allow(clippy::unwrap_used)]

use std::process::{Command, Output};
use std::sync::{Mutex, MutexGuard, PoisonError};

/// Held while a test starts a command, and while a test holds a directory that must be free after it.
///
/// The tests run as threads of one process. A child has a copy of every open file of the process until
/// its own program starts, and with a copy of the directory that another test holds, it keeps the lock
/// on it for that moment after the test let it go.
static STARTS: Mutex<()> = Mutex::new(());

pub fn no_start_meanwhile() -> MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

pub fn output(command: &mut Command) -> Output {
    let _alone = no_start_meanwhile();
    command.output().unwrap()
}
