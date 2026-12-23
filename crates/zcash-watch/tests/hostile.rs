//! What a hostile host or server can put in front of this crate: a wallet file with unusual modes,
//! links, a wallet file swapped or cut short, a second process, blocks and transaction bytes a
//! hostile server could send. Nothing here reaches a network.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{mpsc, Arc, OnceLock};
use std::time::Duration;

use orchard::builder::{Builder, BundleType};
use orchard::bundle::{Authorized, BundleVersion};
use orchard::primitives::redpallas::Signature;
use orchard::value::NoteValue;
use orchard::{Anchor, Proof};
use pay_core::datadir::{DataDir, DataDirError};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use support::{
    birthday, blocks, data_dir, key, key_text, memo, mode, put, state_before, transaction, Pool,
    Transfer, HEIGHT,
};
use zcash_keys::keys::UnifiedSpendingKey;
use zcash_primitives::transaction::{Authorized as TxAuthorized, TransactionData};
use zcash_protocol::consensus::{BlockHeight, BranchId, TEST_NETWORK};
use zcash_protocol::value::ZatBalance;
use zcash_watch::{
    found, read_payment, tip_height, Found, Lightwalletd, PaymentError, Place, SourceError, Wallet,
    WalletError, WalletScan, MEMO_BYTES, WALLET_FILE,
};

const TIP: u32 = HEIGHT + 10;
const BESIDE: [&str; 4] = ["", "-wal", "-shm", "-journal"];

fn to(seed: u8, position: u32, value_zat: u64, text: &str) -> Transfer {
    Transfer {
        owner: seed,
        sender: None,
        receiver: key(seed).address(position).unwrap().receiver,
        value_zat,
        memo: memo(text),
    }
}

fn mined(bytes: &[u8]) -> Found {
    Found {
        bytes: bytes.to_vec(),
        place: Place::Mined(HEIGHT),
    }
}

fn names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn chmod(path: &Path, bits: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(bits)).unwrap();
}

/// The bytes of a closed wallet that holds account 0 with the key of seed 1, made once.
fn wallet_bytes() -> &'static [u8] {
    static BYTES: OnceLock<Vec<u8>> = OnceLock::new();
    BYTES.get_or_init(|| {
        let (tmp, dir) = data_dir();
        let mut wallet = Wallet::open(&dir).unwrap();
        wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
        drop(wallet);
        assert_eq!(names(tmp.path()), [WALLET_FILE]);
        std::fs::read(tmp.path().join(WALLET_FILE)).unwrap()
    })
}

/// A data directory that holds a copy of that wallet.
fn with_wallet() -> (tempfile::TempDir, Arc<DataDir>) {
    let (tmp, dir) = data_dir();
    put(&tmp.path().join(WALLET_FILE), wallet_bytes(), 0o600);
    (tmp, dir)
}

/// A database file made by the database library itself, beside the product.
fn database(path: &Path, statements: &str) -> Vec<u8> {
    let conn = rusqlite::Connection::open(path).unwrap();
    conn.execute_batch(statements).unwrap();
    drop(conn);
    chmod(path, 0o600);
    std::fs::read(path).unwrap()
}

/// `Wallet::open` in a thread of its own, so a call that never returns fails the test instead of
/// holding it.
fn open_within(dir: &Arc<DataDir>, limit: Duration) -> Option<Result<Wallet, WalletError>> {
    let (tell, told) = mpsc::channel();
    let dir = dir.clone();
    std::thread::spawn(move || {
        let _ = tell.send(Wallet::open(&dir));
    });
    told.recv_timeout(limit).ok()
}

// ---------------------------------------------------------------------------------------------
// File modes

/// Every bit for the group or for others, not only the read bits; each file the library may leave.
#[test]
fn a_wallet_file_with_any_bit_for_others_is_refused() {
    for beside in BESIDE {
        for bits in [
            0o610, 0o601, 0o611, 0o650, 0o605, 0o620, 0o602, 0o660, 0o606, 0o677, 0o640, 0o604,
        ] {
            let (tmp, dir) = with_wallet();
            let name = format!("{WALLET_FILE}{beside}");
            let path = tmp.path().join(&name);
            if !beside.is_empty() {
                put(&path, b"", 0o600);
            }
            chmod(&path, bits);
            assert_eq!(mode(&path), bits);
            let refused = Wallet::open(&dir);
            // A file others can write is refused by the directory, one they can read or run by
            // the wallet: both before the file is opened.
            let expected = if bits & 0o022 != 0 {
                matches!(
                    &refused,
                    Err(WalletError::DataDir(DataDirError::FileMode(found, mode)))
                        if *found == name && *mode == bits
                )
            } else {
                matches!(
                    &refused,
                    Err(WalletError::Readable(found, mode)) if *found == name && *mode == bits
                )
            };
            assert!(expected, "{name} {bits:o} {refused:?}");
            assert!(std::fs::read(tmp.path().join(WALLET_FILE)).unwrap() == wallet_bytes());
            assert_eq!(mode(&path), bits);
        }
    }
}

/// The special bits of a mode are refused by the directory before the wallet looks.
#[test]
fn a_wallet_file_with_a_special_bit_is_refused() {
    for bits in [0o4600, 0o2600, 0o1600] {
        let (tmp, dir) = with_wallet();
        let path = tmp.path().join(WALLET_FILE);
        chmod(&path, bits);
        if mode(&path) != bits {
            println!("skipped {bits:o}: the system dropped the bit");
            continue;
        }
        let refused = Wallet::open(&dir);
        assert!(
            matches!(
                &refused,
                Err(WalletError::DataDir(DataDirError::FileMode(_, mode))) if *mode == bits
            ),
            "{bits:o} {refused:?}"
        );
    }
}

/// A wallet file its owner may not read or write is an error, never a panic, and is left as it
/// was; with its mode put right it opens with what it held.
#[test]
fn a_wallet_file_its_owner_cannot_use_is_an_error() {
    for bits in [0o000, 0o200, 0o400] {
        let (tmp, dir) = with_wallet();
        let path = tmp.path().join(WALLET_FILE);
        chmod(&path, bits);
        match Wallet::open(&dir) {
            Err(_) => {}
            // Opened to read only: nothing can be written through it.
            Ok(mut wallet) => {
                assert_eq!(bits, 0o400);
                assert!(wallet.viewing_key(0).unwrap().is_some());
                assert!(wallet.import(1, &key(2), &birthday(HEIGHT)).is_err());
            }
        }
        assert_eq!(mode(&path), bits);
        chmod(&path, 0o600);
        assert!(std::fs::read(&path).unwrap() == wallet_bytes(), "{bits:o}");
        let wallet = Wallet::open(&dir).unwrap();
        assert!(wallet.viewing_key(0).unwrap().is_some());
        assert!(wallet.viewing_key(1).unwrap().is_none());
    }
}

/// The modes of the wallet file and of what the library leaves beside it do not come from the
/// umask of the process: a process that masks nothing makes them for the owner alone as well.
/// The other tests run under the umask of whoever runs them, which hides a file made too open.
#[test]
fn the_wallet_file_is_private_under_a_umask_that_masks_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    chmod(tmp.path(), 0o700);
    let own = std::env::current_exe().unwrap();
    let ran = Command::new("sh")
        .arg("-c")
        .arg("umask 000 && exec \"$0\" \"$@\"")
        .arg(own)
        .args(["made_under_the_umask_of_the_caller", "--exact", "--ignored"])
        .env("ZCASH_WATCH_TEST_DIR", tmp.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(ran.status.success(), "{said}");
    assert!(said.contains("1 passed"), "{said}");
    let found = names(tmp.path());
    assert!(found.contains(&WALLET_FILE.to_owned()), "{found:?}");
    for name in &found {
        assert_eq!(mode(&tmp.path().join(name)), 0o600, "{name}");
    }
}

/// The part of the test above that runs in a process of its own.
#[test]
#[ignore = "run by the_wallet_file_is_private_under_a_umask_that_masks_nothing"]
fn made_under_the_umask_of_the_caller() {
    let Some(path) = std::env::var_os("ZCASH_WATCH_TEST_DIR") else {
        return;
    };
    let path = Path::new(&path);
    let dir = Arc::new(DataDir::open(path).unwrap());
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    let paid = transaction(Pool::Paid, &[to(1, 0, 1_000, "test")]);
    wallet
        .scan(&blocks(HEIGHT, &[&[&paid]]), &state_before(HEIGHT), 10)
        .unwrap();
    // While the wallet is open, with whatever the library keeps beside it.
    for name in names(path) {
        assert!(name.starts_with(WALLET_FILE), "{name}");
        assert_eq!(mode(&path.join(&name)), 0o600, "{name}");
    }
}

// ---------------------------------------------------------------------------------------------
// Links and things that are not files

#[test]
fn what_is_not_a_plain_file_of_the_directory_is_refused_before_it_is_opened() {
    let (other_tmp, _other) = with_wallet();
    let elsewhere = other_tmp.path().join(WALLET_FILE);
    for beside in BESIDE {
        let name = format!("{WALLET_FILE}{beside}");
        for kind in [
            "dangling link",
            "link to a wallet",
            "directory",
            "fifo",
            "second name",
        ] {
            let (tmp, dir) = data_dir();
            let path = tmp.path().join(&name);
            match kind {
                "dangling link" => std::os::unix::fs::symlink("nowhere", &path).unwrap(),
                "link to a wallet" => std::os::unix::fs::symlink(&elsewhere, &path).unwrap(),
                "directory" => std::fs::create_dir(&path).unwrap(),
                "fifo" => {
                    let made = Command::new("mkfifo")
                        .arg("-m")
                        .arg("600")
                        .arg(&path)
                        .status();
                    if !made.is_ok_and(|status| status.success()) {
                        println!("skipped {name}: no mkfifo");
                        continue;
                    }
                }
                _ => std::fs::hard_link(&elsewhere, &path).unwrap(),
            }
            let opened = open_within(&dir, Duration::from_secs(30));
            let Some(refused) = opened else {
                panic!("{name}: {kind}: the open did not return");
            };
            let expected = match kind {
                "second name" => matches!(
                    &refused,
                    Err(WalletError::DataDir(DataDirError::Linked(found))) if *found == name
                ),
                _ => matches!(
                    &refused,
                    Err(WalletError::DataDir(DataDirError::NotAFile(found))) if *found == name
                ),
            };
            assert!(expected, "{name}: {kind}: {refused:?}");
            assert_eq!(names(tmp.path()), [name.as_str()], "{kind}");
            assert!(
                std::fs::read(&elsewhere).unwrap() == wallet_bytes(),
                "{kind}"
            );
            if kind == "second name" {
                std::fs::remove_file(&path).unwrap();
            }
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A wallet file swapped for another database

/// The mark is read from a file the database library wrote, not from bytes placed by the test.
#[test]
fn the_wallet_file_carries_the_mark_of_the_wallet() {
    let bytes = wallet_bytes();
    assert_eq!(&bytes[..16], b"SQLite format 3\0");
    assert_eq!(&bytes[68..72], b"zwlt");
}

#[test]
fn a_database_of_another_program_in_the_place_of_the_wallet_is_refused() {
    for foreign in [
        // The mark of the other database of this service.
        "PRAGMA application_id = 2054185337; CREATE TABLE held (x);",
        // No mark, but written to.
        "CREATE TABLE held (x);",
        "CREATE TABLE held (x); INSERT INTO held VALUES (1);",
        // No mark and no table, but a version of its own.
        "PRAGMA user_version = 7;",
        // The mark of the wallet with one bit changed.
        "PRAGMA application_id = 2054646901; CREATE TABLE held (x);",
    ] {
        let (tmp, dir) = data_dir();
        let path = tmp.path().join(WALLET_FILE);
        let before = database(&path, foreign);
        assert!(before.len() >= 100, "{foreign}");
        let refused = Wallet::open(&dir);
        assert!(
            matches!(refused, Err(WalletError::NotOurs)),
            "{foreign}: {refused:?}"
        );
        assert!(std::fs::read(&path).unwrap() == before, "{foreign}");
        assert_eq!(names(tmp.path()), [WALLET_FILE], "{foreign}");
    }
}

/// A database that was made and never written to is a wallet that was never written: it is taken,
/// and it has the mark afterwards.
#[test]
fn a_database_nothing_was_written_to_becomes_the_wallet() {
    let (tmp, dir) = data_dir();
    let path = tmp.path().join(WALLET_FILE);
    let before = database(&path, "PRAGMA application_id = 0;");
    assert!(
        before.len() >= 100,
        "the library wrote no header: {}",
        before.len()
    );
    assert_eq!(&before[68..72], [0; 4]);
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    drop(wallet);
    assert_eq!(&std::fs::read(&path).unwrap()[68..72], b"zwlt");
}

/// With a wallet open, the head of the file is not read again (closing that read would drop the
/// locks of the open wallet). A file of another program put in its place is refused all the same.
#[test]
fn a_database_of_another_program_put_under_an_open_wallet_is_refused() {
    let (tmp, dir) = with_wallet();
    let first = Wallet::open(&dir).unwrap();
    let path = tmp.path().join(WALLET_FILE);
    let other = tempfile::tempdir().unwrap();
    let before = database(
        &other.path().join("held"),
        "PRAGMA application_id = 2054185337; CREATE TABLE held (x);",
    );
    std::fs::rename(other.path().join("held"), &path).unwrap();
    let refused = Wallet::open(&dir);
    assert!(matches!(refused, Err(WalletError::NotOurs)), "{refused:?}");
    assert!(std::fs::read(&path).unwrap() == before);
    drop(first);
    assert!(matches!(Wallet::open(&dir), Err(WalletError::NotOurs)));
    assert!(std::fs::read(&path).unwrap() == before);
}

// ---------------------------------------------------------------------------------------------
// A wallet file cut short or damaged

/// A wallet file cut at any length is an error and never a panic, the file is left as it was
/// found, and the next wallet of the process opens.
#[test]
fn a_wallet_file_cut_short_is_refused_and_left_alone() {
    let whole = wallet_bytes();
    for size in [
        1,
        15,
        16,
        99,
        100,
        101,
        511,
        512,
        4095,
        4096,
        4097,
        whole.len() / 2,
        whole.len() - 1,
    ] {
        let (tmp, dir) = data_dir();
        let path = tmp.path().join(WALLET_FILE);
        put(&path, &whole[..size], 0o600);
        let opened = Wallet::open(&dir);
        match opened {
            Err(WalletError::NotOurs) => assert!(size < 100, "{size}"),
            Err(_) => assert!(size >= 100, "{size}"),
            // Whole pages of the file are there and the library read none of the missing ones.
            Ok(wallet) => {
                assert!(size >= 4096, "{size}");
                let _ = wallet.viewing_key(0);
                let _ = wallet.fully_scanned();
                let _ = wallet.detected_since(0);
            }
        }
        assert!(std::fs::read(&path).unwrap() == whole[..size], "{size}");
    }
    let (_tmp, dir) = with_wallet();
    assert!(Wallet::open(&dir)
        .unwrap()
        .viewing_key(0)
        .unwrap()
        .is_some());
}

/// Bytes changed in the middle of the file: an error or an answer, never a panic.
#[test]
fn a_wallet_file_with_changed_bytes_does_not_panic() {
    let whole = wallet_bytes();
    for at in [
        16usize,
        18,
        28,
        40,
        56,
        100,
        105,
        4096,
        4100,
        whole.len() / 2,
        whole.len() - 1,
    ] {
        let (tmp, dir) = data_dir();
        let mut changed = whole.to_vec();
        for byte in changed.iter_mut().skip(at).take(8) {
            *byte ^= 0xff;
        }
        put(&tmp.path().join(WALLET_FILE), &changed, 0o600);
        if let Ok(mut wallet) = Wallet::open(&dir) {
            let _ = wallet.viewing_key(0);
            let _ = wallet.fully_scanned();
            let _ = wallet.detected_since(0);
            let _ = wallet.import(1, &key(2), &birthday(HEIGHT));
        }
    }
}

// ---------------------------------------------------------------------------------------------
// A second process, a second writer

#[test]
fn a_directory_in_use_is_not_opened_a_second_time() {
    let (tmp, dir) = with_wallet();
    let wallet = Wallet::open(&dir).unwrap();
    assert!(matches!(
        DataDir::open(tmp.path()),
        Err(DataDirError::InUse)
    ));

    // Another process: this test binary, started again to run one ignored test.
    let ran = Command::new(std::env::current_exe().unwrap())
        .args([
            "opened_by_another_process",
            "--exact",
            "--ignored",
            "--nocapture",
        ])
        .env("ZCASH_WATCH_TEST_DIR", tmp.path())
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&ran.stdout).into_owned();
    assert!(ran.status.success(), "{said}");
    assert!(said.contains("another process: in use"), "{said}");

    assert!(wallet.viewing_key(0).unwrap().is_some());
    drop(wallet);
    drop(dir);
    assert!(DataDir::open(tmp.path()).is_ok());
}

#[test]
#[ignore = "run by a_directory_in_use_is_not_opened_a_second_time"]
fn opened_by_another_process() {
    let Some(path) = std::env::var_os("ZCASH_WATCH_TEST_DIR") else {
        return;
    };
    match DataDir::open(Path::new(&path)) {
        Err(DataDirError::InUse) => println!("another process: in use"),
        other => println!("another process: {:?}", other.map(|_| "opened")),
    }
}

/// Another connection holds the file for a moment. A question of the wallet waits for one that
/// shuts everyone out; a write tells what it does against one that only reserved its own write.
#[test]
fn a_question_waits_for_a_connection_that_holds_the_file_for_a_moment() {
    for (begin, write) in [("BEGIN EXCLUSIVE", false), ("BEGIN IMMEDIATE", true)] {
        let (tmp, dir) = with_wallet();
        let mut wallet = Wallet::open(&dir).unwrap();
        let path = tmp.path().join(WALLET_FILE);
        let (tell, told) = mpsc::channel();
        let holder = std::thread::spawn(move || {
            let conn = rusqlite::Connection::open(path).unwrap();
            conn.execute_batch(begin).unwrap();
            tell.send(()).unwrap();
            std::thread::sleep(Duration::from_millis(1500));
            conn.execute_batch("COMMIT").unwrap();
        });
        told.recv().unwrap();
        let started = std::time::Instant::now();
        if write {
            // Only that it ends is checked here; what the wallet holds afterwards is checked below.
            let _ = wallet.import(1, &key(2), &birthday(HEIGHT));
        } else {
            assert!(wallet.viewing_key(0).unwrap().is_some());
            assert!(started.elapsed() > Duration::from_millis(500));
        }
        holder.join().unwrap();
        // Either way the wallet goes on afterwards.
        if wallet.viewing_key(1).unwrap().is_none() {
            wallet.import(1, &key(2), &birthday(HEIGHT)).unwrap();
        }
        assert!(wallet.viewing_key(1).unwrap().is_some());
    }
}

// ---------------------------------------------------------------------------------------------
// Blocks a hostile server could send to the scan

/// Each block is wrong in one way. The scan refuses it, reads what it can, or ends in a panic of
/// the wallet library; the wallet scans the true chain afterwards in each case.
#[test]
fn a_block_that_is_wrong_in_one_way_leaves_a_wallet_that_scans_the_true_chain() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 1_000, "test")]);
    type Change = fn(&mut support::Blocks);
    let changes: [(&str, Change); 14] = [
        ("commitment of 31 bytes", |b| {
            b.0[0].vtx[0].ironwood_actions[0].cmx.truncate(31)
        }),
        ("commitment of 33 bytes", |b| {
            b.0[0].vtx[0].ironwood_actions[0].cmx.push(0)
        }),
        ("commitment not in the field", |b| {
            b.0[0].vtx[0].ironwood_actions[0].cmx = vec![0xff; 32]
        }),
        ("nullifier of 31 bytes", |b| {
            b.0[0].vtx[0].ironwood_actions[0].nullifier.truncate(31)
        }),
        ("nullifier not in the field", |b| {
            b.0[0].vtx[0].ironwood_actions[0].nullifier = vec![0xff; 32];
        }),
        ("key of 31 bytes", |b| {
            b.0[0].vtx[0].ironwood_actions[0].ephemeral_key.truncate(31)
        }),
        ("key not on the curve", |b| {
            b.0[0].vtx[0].ironwood_actions[0].ephemeral_key = vec![0xff; 32];
        }),
        ("ciphertext cut", |b| {
            b.0[0].vtx[0].ironwood_actions[0].ciphertext.truncate(51)
        }),
        ("ciphertext too long", |b| {
            b.0[0].vtx[0].ironwood_actions[0].ciphertext.push(0)
        }),
        ("ciphertext empty", |b| {
            b.0[0].vtx[0].ironwood_actions[0].ciphertext.clear()
        }),
        ("transaction id of 31 bytes", |b| {
            b.0[0].vtx[0].txid.truncate(31)
        }),
        ("block hash of 31 bytes", |b| b.0[0].hash.truncate(31)),
        ("previous hash of another chain", |b| {
            b.0[0].prev_hash = vec![9; 32]
        }),
        ("no tree sizes", |b| b.0[0].chain_metadata = None),
    ];
    let mut stopped = Vec::new();
    for (what, change) in changes {
        let (_tmp, dir) = with_wallet();
        let mut wallet = Wallet::open(&dir).unwrap();
        let mut chain = blocks(HEIGHT, &[&[&paid]]);
        change(&mut chain);
        let scanned = scan_caught(&mut wallet, &chain);
        if scanned.is_none() {
            stopped.push(what);
        }
        let detected = wallet.detected_since(0).unwrap();
        if scanned != Some(true) {
            assert_eq!(detected, [], "{what}");
            assert_eq!(wallet.fully_scanned().unwrap(), None, "{what}");
            // The true chain is scanned after the refusal.
            wallet
                .scan(&blocks(HEIGHT, &[&[&paid]]), &state_before(HEIGHT), 10)
                .unwrap();
            assert_eq!(wallet.detected_since(0).unwrap().len(), 1, "{what}");
        }
    }
    // The wallet library ends the call with a panic for these two. The wallet of the
    // test goes on afterwards; a caller that does not catch it loses its task.
    assert_eq!(
        stopped,
        ["transaction id of 31 bytes", "block hash of 31 bytes"],
        "zcash_client_backend 0.26.0 panics for these; if it returns an error now, shorten this \
         list and the `# Panics` text of `Wallet::scan`"
    );
}

/// `Some(true)` when the block was scanned, `Some(false)` when it was refused, `None` when the
/// library panicked.
fn scan_caught(wallet: &mut Wallet, chain: &support::Blocks) -> Option<bool> {
    let scan = std::panic::AssertUnwindSafe(|| wallet.scan(chain, &state_before(HEIGHT), 10));
    std::panic::catch_unwind(scan)
        .ok()
        .map(|scanned| scanned.is_ok())
}

/// Heights a server could give a block: nothing is listed at a height the block does not have. A
/// height above 32 bits ends the scan in a panic of the wallet library.
#[test]
fn a_block_at_a_height_that_does_not_fit_is_not_listed() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 1_000, "test")]);
    for height in [
        0,
        1,
        u64::from(HEIGHT) - 1,
        u64::from(HEIGHT) + 1,
        u64::from(u32::MAX),
        u64::from(u32::MAX) + 1,
        u64::MAX,
    ] {
        let (_tmp, dir) = with_wallet();
        let mut wallet = Wallet::open(&dir).unwrap();
        let mut chain = blocks(HEIGHT, &[&[&paid]]);
        chain.0[0].height = height;
        let scanned = scan_caught(&mut wallet, &chain);
        // A height of more than 32 bits is a panic of the wallet library.
        assert_eq!(
            scanned.is_none(),
            height > u64::from(u32::MAX),
            "{height}: zcash_client_backend 0.26.0 panics above 32 bits only; if this changed, \
             change the `# Panics` text of `Wallet::scan`"
        );
        assert_eq!(wallet.detected_since(HEIGHT).unwrap(), [], "{height}");
        let known = wallet.detected_since(0).unwrap();
        assert!(
            known.iter().all(|found| found.height == HEIGHT),
            "{height}: {known:?}"
        );
    }
}

// ---------------------------------------------------------------------------------------------
// Answers of a server

#[test]
fn heights_at_the_edges_are_read_or_refused() {
    assert_eq!(tip_height(u64::from(u32::MAX)), Ok(u32::MAX));
    assert!(tip_height(u64::from(u32::MAX) + 1).is_err());
    assert!(tip_height(1 << 32).is_err());
    assert!(tip_height(u64::MAX).is_err());
    assert!(tip_height(0).is_err());
    // A height whose low 32 bits are a fine height is not that height.
    let wrapped = (1u64 << 32) + u64::from(HEIGHT);
    assert!(tip_height(wrapped).is_err());
    assert!(found(vec![1], wrapped, TIP).is_err());
    assert!(found(vec![1], u64::from(TIP) + 1, TIP).is_err());
    assert!(found(vec![1], u64::from(u32::MAX), u32::MAX - 1).is_err());
    assert_eq!(
        found(vec![1], u64::from(u32::MAX), u32::MAX).unwrap().place,
        Place::Mined(u32::MAX)
    );
    assert_eq!(found(vec![1], 1, 1).unwrap().place, Place::Mined(1));
    assert_eq!(
        found(vec![1], u64::MAX - 1, u32::MAX),
        Err(SourceError::Answer("mined height"))
    );
}

// ---------------------------------------------------------------------------------------------
// Transaction bytes

/// A bundle of test outputs in one pool, without what makes it valid.
fn bundle(pool: Pool, transfers: &[Transfer]) -> Option<orchard::Bundle<Authorized, ZatBalance>> {
    if transfers.is_empty() {
        return None;
    }
    let version = match pool {
        Pool::Paid => BundleVersion::ironwood_v3(),
        Pool::Older => BundleVersion::orchard_v3(),
    };
    let mut builder = Builder::new(
        BundleType::DEFAULT,
        version,
        version.default_flags(),
        Anchor::empty_tree(),
    )
    .unwrap();
    for transfer in transfers {
        let recipient = orchard::Address::from_raw_address_bytes(&transfer.receiver).unwrap();
        let value = NoteValue::from_raw(transfer.value_zat);
        let spending = UnifiedSpendingKey::from_seed(
            &TEST_NETWORK,
            &[transfer.owner; 32],
            zip32::AccountId::ZERO,
        )
        .unwrap();
        let full = spending
            .to_unified_full_viewing_key()
            .orchard()
            .unwrap()
            .clone();
        match pool {
            Pool::Paid => builder
                .add_output(None, recipient, value, transfer.memo)
                .unwrap(),
            Pool::Older => builder
                .add_change_output(full, None, recipient, value, transfer.memo)
                .unwrap(),
        }
    }
    let (bundle, _) = builder
        .build::<ZatBalance>(UnwrapErr(SysRng))
        .unwrap()
        .unwrap();
    let actions = bundle.actions().len();
    Some(bundle.map_authorization(
        &mut (),
        |_, _, _| Signature::from([0u8; 64]),
        |_, _| {
            Authorized::from_parts(
                Proof::new(vec![0u8; Proof::expected_proof_size(actions)]),
                Signature::from([0u8; 64]),
            )
        },
    ))
}

/// One transaction with outputs in both pools: its id and its bytes.
fn in_both_pools(paid: &[Transfer], older: &[Transfer]) -> ([u8; 32], Vec<u8>) {
    let data: TransactionData<TxAuthorized> = TransactionData::from_parts_v6(
        BranchId::Nu6_3,
        0,
        BlockHeight::from_u32(0),
        None,
        None,
        bundle(Pool::Older, older),
        bundle(Pool::Paid, paid),
    );
    let made = data.freeze().unwrap();
    let mut bytes = Vec::new();
    made.write(&mut bytes).unwrap();
    (*made.txid().as_ref(), bytes)
}

/// The height the tests mine at has the rules the test transactions are made for.
#[test]
fn the_test_height_has_the_rules_of_the_test_transactions() {
    for height in [HEIGHT, TIP, TIP + 1] {
        let rules = BranchId::for_height(&TEST_NETWORK, BlockHeight::from_u32(height));
        assert_eq!(rules, BranchId::Nu6_3, "{height}");
    }
}

/// Outputs in the pool payments are made in and in the older pool, in one transaction: the first
/// are the payment, the others are counted and nothing else.
#[test]
fn a_transaction_with_outputs_in_both_pools_pays_what_is_in_the_paid_pool() {
    let (txid, bytes) = in_both_pools(
        &[to(1, 0, 100, "paid"), to(2, 0, 7, "other account")],
        &[to(1, 0, 5_000, "older"), to(1, 1, 6_000, "older")],
    );
    let payment = read_payment(&key(1), &txid, &mined(&bytes), TIP).unwrap();
    assert_eq!(payment.outputs.len(), 1, "{payment:?}");
    assert_eq!(payment.outputs[0].value_zat, 100);
    assert_eq!(payment.outputs[0].memo[..], memo("paid")[..]);
    assert_eq!(payment.elsewhere, 2);
    let other = read_payment(&key(2), &txid, &mined(&bytes), TIP).unwrap();
    assert_eq!(other.outputs.len(), 1);
    assert_eq!(other.outputs[0].value_zat, 7);
    assert_eq!(other.elsewhere, 0);
    let stranger = read_payment(&key(3), &txid, &mined(&bytes), TIP).unwrap();
    assert_eq!((stranger.outputs.len(), stranger.elsewhere), (0, 0));
}

/// Outputs that look alike are each their own output; a value of zero and a memo that is no text
/// are handed on as they are.
#[test]
fn outputs_are_handed_on_as_they_are() {
    let twin = to(1, 0, 100, "same");
    let same = Transfer {
        ..to(1, 0, 100, "same")
    };
    let nothing = to(1, 0, 0, "zero");
    let most = to(1, 0, 2_099_999_999_999_000, "nearly all the money");
    let raw = Transfer {
        memo: [0xff; MEMO_BYTES],
        ..to(1, 0, 1, "")
    };
    let paid = transaction(Pool::Paid, &[twin, same, nothing, most, raw]);
    let payment = read_payment(&key(1), &paid.txid, &mined(&paid.bytes), TIP).unwrap();
    assert_eq!(payment.outputs.len(), 5);
    let mut indexes: Vec<u32> = payment.outputs.iter().map(|output| output.index).collect();
    assert!(
        indexes.windows(2).all(|pair| pair[0] < pair[1]),
        "{indexes:?}"
    );
    indexes.dedup();
    assert_eq!(indexes.len(), 5);
    let mut values: Vec<u64> = payment
        .outputs
        .iter()
        .map(|output| output.value_zat)
        .collect();
    values.sort_unstable();
    assert_eq!(values, [0, 1, 100, 100, 2_099_999_999_999_000]);
    let raw = payment
        .outputs
        .iter()
        .find(|output| output.value_zat == 1)
        .unwrap();
    assert_eq!(raw.memo[..], [0xff; MEMO_BYTES][..]);
    let both: Vec<_> = payment
        .outputs
        .iter()
        .filter(|o| o.value_zat == 100)
        .collect();
    assert_eq!(both[0].memo, both[1].memo);
    assert_eq!(both[0].receiver, both[1].receiver);
}

/// An output the account sent to itself is one payment, not two.
#[test]
fn an_output_the_account_sent_to_itself_is_counted_once() {
    let sent = transaction(
        Pool::Paid,
        &[Transfer {
            sender: Some(1),
            ..to(1, 0, 100, "a")
        }],
    );
    let payment = read_payment(&key(1), &sent.txid, &mined(&sent.bytes), TIP).unwrap();
    assert_eq!(payment.outputs.len(), 1, "{payment:?}");
    assert_eq!(payment.elsewhere, 0);
}

/// A transaction cut short is refused as no transaction.
#[test]
fn a_transaction_cut_short_is_refused() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let key = key(1);
    // Each length at the head, where the counts and lengths are, then every 13th and the last.
    let last = paid.bytes.len() - 1;
    for size in (0..last)
        .filter(|size| *size < 300 || size % 13 == 0)
        .chain([last])
    {
        assert_eq!(
            read_payment(&key, &paid.txid, &mined(&paid.bytes[..size]), TIP),
            Err(PaymentError::NotATransaction),
            "{size} of {}",
            paid.bytes.len()
        );
    }
}

/// One changed byte anywhere: the bytes are refused, or they are the transaction that was asked
/// for with the outputs it had. Never a panic and never another payment under the same id.
#[test]
fn a_changed_byte_never_gives_another_payment_under_the_same_id() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let key = key(1);
    let true_payment = read_payment(&key, &paid.txid, &mined(&paid.bytes), TIP).unwrap();
    let (mut refused, mut same, mut other_id) = (0, 0, 0);
    let places = (0..paid.bytes.len()).filter(|at| *at < 300 || at % 13 == 0);
    for at in places {
        let mut changed = paid.bytes.clone();
        changed[at] ^= 0x01;
        match read_payment(&key, &paid.txid, &mined(&changed), TIP) {
            Err(PaymentError::NotATransaction) => refused += 1,
            Err(PaymentError::OtherTransaction) => other_id += 1,
            Ok(payment) => {
                assert_eq!(payment, true_payment, "byte {at}");
                same += 1;
            }
        }
    }
    println!(
        "{} bytes: {refused} not a transaction, {other_id} another id, {same} the same payment",
        paid.bytes.len()
    );
    assert!(other_id > 0);
}

/// Wherever the server says the transaction is, and whatever tip it gives, the bytes are read
/// without a panic.
#[test]
fn any_place_and_any_tip_are_read_without_a_panic() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    for tip in [0, 1, HEIGHT - 1, HEIGHT, u32::MAX - 1, u32::MAX] {
        for place in [
            Place::Mempool,
            Place::NotOnChain,
            Place::Mined(0),
            Place::Mined(1),
            Place::Mined(HEIGHT),
            Place::Mined(u32::MAX),
        ] {
            let found = Found {
                bytes: paid.bytes.clone(),
                place,
            };
            let payment = read_payment(&key(1), &paid.txid, &found, tip).unwrap();
            assert_eq!(payment.outputs.len(), 1, "{place:?} {tip}");
            assert_eq!(payment.outputs[0].value_zat, 100, "{place:?} {tip}");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// The address of the server

/// Addresses with a name and password, or that are not `https`, written in less usual ways.
#[tokio::test]
async fn an_address_written_in_an_unusual_way_is_refused_or_has_no_credentials() {
    let _ = pay_core::tls::install_tls_provider();
    let deadline = Duration::from_millis(300);
    let mut taken = Vec::new();
    for bad in [
        "HTTPS://lightwalletd.example",
        "Https://lightwalletd.example",
        " https://lightwalletd.example",
        "https://lightwalletd.example\n",
        "https://lightwalletd.example\t",
        "https://\tlightwalletd.example",
        "https:// lightwalletd.example",
        "https:///lightwalletd.example",
        "https://:443",
        "https://user:secret@lightwalletd.example:443",
        "https://lightwalletd.example/path@part",
        "https://lightwalletd.example/a b",
        "https://[::1",
        "https:lightwalletd.example",
        "https:/lightwalletd.example",
        "https//lightwalletd.example",
        "ftp://lightwalletd.example",
        "ws://lightwalletd.example",
        "unix:///run/lightwalletd.sock",
        "https://lightwalletd.example\\@other.example",
        "https://lightwalletd.example\u{0}",
        "https://127.0.0.1:99999",
        "https://127.0.0.1:65536",
        "https://127.0.0.1:port",
        "https://127.0.0.1:-1",
        "https://127.0.0.1:",
        "https://[::1]:",
    ] {
        let made = Lightwalletd::new(bad, deadline);
        if made.err() != Some(SourceError::Url) {
            taken.push(bad);
        }
    }
    assert_eq!(taken, [""; 0]);
    for good in [
        "https://lightwalletd.example",
        "https://lightwalletd.example:443",
        "https://lightwalletd.example:443/",
        "https://127.0.0.1:9067",
        "https://[::1]:9067",
    ] {
        assert!(Lightwalletd::new(good, deadline).is_ok(), "{good}");
    }
}

/// The keys of these tests are keys of the test network.
#[test]
fn the_key_of_the_tests_is_a_test_key() {
    assert!(key_text(1).starts_with("uviewtest"));
}

// ---------------------------------------------------------------------------------------------
// A reorganisation of the chain

/// Two blocks are replaced after they were scanned, and a payment is mined in one of them. The
/// contract of `WalletScan`: the scanned height is the same before and after, a cursor at that
/// height does not list the payment, and a cursor below the replaced blocks does.
#[test]
fn a_payment_mined_by_a_reorganisation_is_listed_from_a_cursor_below_it_only() {
    use zcash_client_backend::data_api::{chain::ChainState, WalletWrite};
    use zcash_client_sqlite::{util::SystemClock, WalletDb};
    use zcash_primitives::block::BlockHash;

    let (tmp, dir) = with_wallet();
    let late = transaction(Pool::Paid, &[to(1, 0, 1_000, "late")]);
    let moved = transaction(Pool::Paid, &[to(1, 0, 2_000, "moved")]);
    let mut wallet = Wallet::open(&dir).unwrap();
    let first = blocks(HEIGHT, &[&[], &[], &[&moved]]);
    wallet.scan(&first, &state_before(HEIGHT), 10).unwrap();
    let cursor = wallet.fully_scanned().unwrap().unwrap();
    assert_eq!(cursor, HEIGHT + 2);
    assert_eq!(wallet.detected_since(0).unwrap().len(), 1);
    drop(wallet);

    // A rewind of the wallet, which this crate has no call for yet: done with the library.
    let mut library = WalletDb::for_path(
        tmp.path().join(WALLET_FILE),
        TEST_NETWORK,
        SystemClock,
        UnwrapErr(SysRng),
    )
    .unwrap();
    let kept = BlockHeight::from_u32(HEIGHT);
    assert_eq!(library.truncate_to_height(kept).unwrap(), kept);
    drop(library);

    let mut wallet = Wallet::open(&dir).unwrap();
    // The payment that was in a replaced block is in no block now, so it is not listed.
    assert_eq!(wallet.detected_since(0).unwrap(), []);
    let mut second = blocks(HEIGHT, &[&[], &[&late, &moved], &[]]);
    second.0[1].hash = vec![0x51; 32];
    second.0[2].prev_hash = vec![0x51; 32];
    second.0[2].hash = vec![0x52; 32];
    let prior = ChainState::empty(kept, BlockHash([2; 32]));
    wallet.scan(&second, &prior, 10).unwrap();

    assert_eq!(wallet.fully_scanned().unwrap(), Some(cursor));
    assert_eq!(wallet.detected_since(cursor).unwrap(), []);
    let listed = wallet.detected_since(HEIGHT).unwrap();
    assert_eq!(listed.len(), 2, "{listed:?}");
    assert!(listed.iter().all(|found| found.height == HEIGHT + 1));
    let mut ids: Vec<_> = listed.iter().map(|found| found.txid).collect();
    let mut expected = [late.txid, moved.txid];
    ids.sort_unstable();
    expected.sort_unstable();
    assert_eq!(ids, expected);
}

/// A rollback journal beside the wallet that no stopped write left: an empty one and one that is
/// no journal are not an error of the open, and the wallet keeps what it held.
#[test]
fn a_journal_that_is_no_journal_does_not_change_the_wallet() {
    for left in [&b""[..], &b"x"[..], &[0u8; 512][..]] {
        let (tmp, dir) = with_wallet();
        put(
            &tmp.path().join(format!("{WALLET_FILE}-journal")),
            left,
            0o600,
        );
        let wallet = Wallet::open(&dir).unwrap();
        assert!(wallet.viewing_key(0).unwrap().is_some());
        drop(wallet);
        assert!(std::fs::read(tmp.path().join(WALLET_FILE)).unwrap() == wallet_bytes());
    }
}

/// A journal without its wallet does not stop a new wallet, and is not kept beside it.
#[test]
fn a_journal_without_its_wallet_is_not_kept() {
    let (tmp, dir) = data_dir();
    let path = tmp.path().join(format!("{WALLET_FILE}-journal"));
    put(&path, b"not a journal", 0o600);
    let wallet = Wallet::open(&dir).unwrap();
    assert!(wallet.viewing_key(0).unwrap().is_none());
    drop(wallet);
    assert_eq!(names(tmp.path()), [WALLET_FILE]);
}

// ---------------------------------------------------------------------------------------------
// What the library and the system keep

/// The accounts of the wallet are view-only in the database of the library too.
#[test]
fn an_imported_account_has_no_spending_key_in_the_database() {
    let (tmp, dir) = with_wallet();
    drop(dir);
    let conn = rusqlite::Connection::open(tmp.path().join(WALLET_FILE)).unwrap();
    let flags: Vec<i64> = conn
        .prepare("SELECT has_spend_key FROM accounts")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(flags, [0]);
}

/// Payments are listed by height, whatever order their ids have.
#[test]
fn detected_payments_are_listed_by_height() {
    let (_tmp, dir) = with_wallet();
    let mut wallet = Wallet::open(&dir).unwrap();
    let mut paid: Vec<_> = (0..4)
        .map(|_| transaction(Pool::Paid, &[to(1, 0, 1_000, "test")]))
        .collect();
    // The ids fall while the heights rise, so an order by id alone is another one.
    paid.sort_by_key(|transaction| std::cmp::Reverse(transaction.txid));
    let contents: Vec<Vec<&_>> = paid.iter().map(|transaction| vec![transaction]).collect();
    let contents: Vec<&[&_]> = contents.iter().map(Vec::as_slice).collect();
    wallet
        .scan(&blocks(HEIGHT, &contents), &state_before(HEIGHT), 10)
        .unwrap();
    let listed = wallet.detected_since(0).unwrap();
    let ids: Vec<_> = listed.iter().map(|found| found.txid).collect();
    let expected: Vec<_> = paid.iter().map(|transaction| transaction.txid).collect();
    assert_eq!(ids, expected);
    let heights: Vec<u32> = listed.iter().map(|found| found.height).collect();
    assert_eq!(heights, [HEIGHT, HEIGHT + 1, HEIGHT + 2, HEIGHT + 3]);
}

/// The fields of a header are read where the database library writes them.
#[test]
fn the_head_of_a_file_the_library_wrote_says_whether_it_was_used() {
    for (statements, blank) in [
        ("PRAGMA application_id = 0;", true),
        ("PRAGMA user_version = 7;", false),
        ("CREATE TABLE held (x);", false),
        ("PRAGMA application_id = 5;", false),
    ] {
        let (tmp, dir) = data_dir();
        database(&tmp.path().join("held.sqlite"), statements);
        let head = dir.database_head("held.sqlite").unwrap().unwrap();
        assert_eq!(head.is_blank(), blank, "{statements}");
    }
}

/// A name that is a path is refused by both readers of the directory.
#[test]
fn a_name_that_leaves_the_directory_is_not_read() {
    let (_tmp, dir) = data_dir();
    for name in ["../wallet.sqlite", "/etc/hostname", "a/b", "", "."] {
        assert!(dir.database_head(name).is_err(), "{name:?}");
        assert!(dir.log_without_database(name).is_err(), "{name:?}");
    }
}
