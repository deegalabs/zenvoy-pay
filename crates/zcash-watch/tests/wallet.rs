//! The wallet database: a private file, view-only accounts, and what it says after a restart.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::path::Path;

use pay_core::datadir::DataDirError;
use support::{
    birthday, blocks, data_dir, key, memo, mode, put, state_before, transaction, Pool, Transfer,
    HEIGHT,
};
use zcash_watch::{Detected, Wallet, WalletError, WalletScan, WALLET_FILE};

fn pay(seed: u8, position: u32, value_zat: u64) -> support::TestTransaction {
    transaction(
        Pool::Paid,
        &[Transfer {
            owner: seed,
            sender: None,
            receiver: key(seed).address(position).unwrap().receiver,
            value_zat,
            memo: memo("test"),
        }],
    )
}

/// Everything the library left in the directory, by name.
fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

/// The names of the tables and views of a closed wallet file, read beside the product.
fn schema(dir: &Path) -> Vec<String> {
    let conn = rusqlite::Connection::open_with_flags(
        dir.join(WALLET_FILE),
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .unwrap();
    let mut names = conn
        .prepare("SELECT name FROM sqlite_schema WHERE type IN ('table', 'view')")
        .unwrap();
    let names = names.query_map([], |row| row.get(0)).unwrap();
    names.map(Result::unwrap).collect()
}

#[test]
fn the_wallet_file_is_made_for_its_owner_alone() {
    let (tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    let paid = pay(1, 0, 1_000);
    wallet
        .scan(&blocks(HEIGHT, &[&[&paid]]), &state_before(HEIGHT), 10)
        .unwrap();
    let found = names(tmp.path());
    assert!(found.contains(&WALLET_FILE.to_owned()), "{found:?}");
    for name in &found {
        assert!(name.starts_with(WALLET_FILE), "{name}");
        assert_eq!(mode(&tmp.path().join(name)), 0o600, "{name}");
    }
    drop(wallet);
    assert_eq!(mode(&tmp.path().join(WALLET_FILE)), 0o600);
    // A closed wallet is one file, and its header says it keeps no write-ahead log.
    assert_eq!(names(tmp.path()), [WALLET_FILE]);
    let head = std::fs::read(tmp.path().join(WALLET_FILE)).unwrap();
    assert_eq!(head[18..20], [1, 1]);
}

#[test]
fn a_wallet_file_that_others_can_read_is_refused() {
    for beside in ["", "-wal", "-shm", "-journal"] {
        for readable in [0o640, 0o604, 0o644] {
            let (tmp, dir) = data_dir();
            drop(Wallet::open(&dir).unwrap());
            let name = format!("{WALLET_FILE}{beside}");
            let path = tmp.path().join(&name);
            if beside.is_empty() {
                std::fs::set_permissions(
                    &path,
                    std::os::unix::fs::PermissionsExt::from_mode(readable),
                )
                .unwrap();
            } else {
                put(&path, b"", readable);
            }
            let before = std::fs::read(tmp.path().join(WALLET_FILE)).unwrap();
            let refused = Wallet::open(&dir);
            assert!(
                matches!(
                    &refused,
                    Err(WalletError::Readable(found, mode)) if *found == name && *mode == readable
                ),
                "{name} {readable:o} {refused:?}"
            );
            assert!(std::fs::read(tmp.path().join(WALLET_FILE)).unwrap() == before);
        }
    }
}

#[test]
fn a_file_that_is_not_the_wallet_of_this_service_is_refused() {
    // The header of a database with the mark of another program.
    let mut other = vec![0u8; 4096];
    other[..16].copy_from_slice(b"SQLite format 3\0");
    other[68..72].copy_from_slice(&0x7a70_6179u32.to_be_bytes());
    for foreign in [&other[..], b"not a database at all"] {
        let (tmp, dir) = data_dir();
        put(&tmp.path().join(WALLET_FILE), foreign, 0o600);
        assert!(matches!(Wallet::open(&dir), Err(WalletError::NotOurs)));
        assert!(std::fs::read(tmp.path().join(WALLET_FILE)).unwrap() == foreign);
        assert_eq!(names(tmp.path()), [WALLET_FILE]);
    }
    // An empty file is a wallet that was never written.
    let (tmp, dir) = data_dir();
    put(&tmp.path().join(WALLET_FILE), b"", 0o600);
    assert!(Wallet::open(&dir).is_ok());
}

/// The wallet library keeps the rollback journal of the database library, so the wallet leaves
/// no log. A log without a wallet is not of this wallet, and is refused like the log of any
/// database of the data directory.
#[test]
fn a_log_without_its_wallet_is_refused() {
    for log in ["-wal", "-shm"] {
        let (tmp, dir) = data_dir();
        put(&tmp.path().join(format!("{WALLET_FILE}{log}")), b"x", 0o600);
        assert!(matches!(Wallet::open(&dir), Err(WalletError::LogAlone)));
        assert_eq!(names(tmp.path()), [format!("{WALLET_FILE}{log}")]);
    }
}

#[test]
fn the_rules_of_the_data_directory_hold_for_the_wallet_file() {
    let (tmp, dir) = data_dir();
    std::os::unix::fs::symlink("/dev/null", tmp.path().join(WALLET_FILE)).unwrap();
    assert!(matches!(
        Wallet::open(&dir),
        Err(WalletError::DataDir(DataDirError::NotAFile(_)))
    ));
}

/// The wallet holds the library's tables and nothing of this service: an invoice is never in the
/// file that holds the viewing keys.
#[test]
fn the_wallet_has_no_table_of_this_service() {
    let (tmp, dir) = data_dir();
    drop(Wallet::open(&dir).unwrap());
    let tables = schema(tmp.path());
    assert!(tables.contains(&"accounts".to_owned()), "{tables:?}");
    for table in &tables {
        for ours in ["invoice", "merchant", "payout", "nonce", "served"] {
            assert!(!table.contains(ours), "{table}");
        }
    }
}

#[test]
fn an_account_is_imported_once_and_can_only_be_read() {
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    assert!(wallet.viewing_key(0).unwrap().is_none());
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    assert!(matches!(
        wallet.import(0, &key(2), &birthday(HEIGHT)),
        Err(WalletError::AccountExists(0))
    ));
    assert!(matches!(
        wallet.import(1, &key(1), &birthday(HEIGHT)),
        Err(WalletError::KeyExists)
    ));
    wallet.import(1, &key(2), &birthday(HEIGHT)).unwrap();
    for (account, seed) in [(0, 1), (1, 2)] {
        let held = wallet.viewing_key(account).unwrap().unwrap();
        assert_eq!(held.address(7).unwrap(), key(seed).address(7).unwrap());
    }
    assert!(wallet.viewing_key(2).unwrap().is_none());
    assert_eq!(format!("{wallet:?}"), "Wallet(..)");
}

/// After a restart the wallet says what it said before: the scanned height, the transactions it
/// found and the keys it holds. Nothing is scanned twice to know it.
#[test]
fn a_restart_resumes_from_the_stored_height() {
    let (_tmp, dir) = data_dir();
    let first = pay(1, 3, 1_000);
    let second = pay(1, 3, 2_000);
    let chain = blocks(HEIGHT, &[&[&first], &[], &[&second]]);

    let mut wallet = Wallet::open(&dir).unwrap();
    assert_eq!(wallet.fully_scanned().unwrap(), None);
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    wallet.scan(&chain, &state_before(HEIGHT), 2).unwrap();
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));
    let found = [Detected {
        txid: first.txid,
        height: HEIGHT,
    }];
    assert_eq!(wallet.detected_since(0).unwrap(), found);
    drop(wallet);

    let wallet = Wallet::open(&dir).unwrap();
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));
    assert_eq!(wallet.detected_since(0).unwrap(), found);
    assert_eq!(wallet.detected_since(HEIGHT).unwrap(), []);
    assert_eq!(
        wallet.viewing_key(0).unwrap().unwrap().address(3).unwrap(),
        key(1).address(3).unwrap()
    );
}

/// What the wallet names is every transaction that pays an account, at any position of it, and no
/// transaction that pays someone else.
#[test]
fn the_wallet_names_the_transactions_that_pay_its_accounts() {
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    wallet.import(1, &key(2), &birthday(HEIGHT)).unwrap();
    let to_first = pay(1, 0, 1_000);
    let to_first_elsewhere = pay(1, 41, 1_000);
    let to_second = pay(2, 0, 1_000);
    let to_a_stranger = pay(3, 0, 1_000);
    let chain = blocks(
        HEIGHT,
        &[
            &[&to_a_stranger, &to_first],
            &[&to_first_elsewhere, &to_second],
        ],
    );
    wallet.scan(&chain, &state_before(HEIGHT), 10).unwrap();

    let mut later = [to_first_elsewhere.txid, to_second.txid];
    later.sort();
    let all = wallet.detected_since(HEIGHT - 1).unwrap();
    assert_eq!(all.len(), 3);
    assert_eq!(
        all[0],
        Detected {
            txid: to_first.txid,
            height: HEIGHT
        }
    );
    assert_eq!([all[1].txid, all[2].txid], later[..]);
    assert_eq!(wallet.detected_since(HEIGHT).unwrap(), all[1..]);
    assert_eq!(wallet.detected_since(HEIGHT + 1).unwrap(), []);
}

#[test]
fn a_second_wallet_of_one_directory_opens_beside_the_first() {
    let (_tmp, dir) = data_dir();
    let mut first = Wallet::open(&dir).unwrap();
    first.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    let second = Wallet::open(&dir).unwrap();
    assert!(second.viewing_key(0).unwrap().is_some());
    drop(first);
    drop(second);
    assert!(Wallet::open(&dir).is_ok());
}
