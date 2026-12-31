//! The viewing keys go into the wallet only when they are the operator's, from a folder nobody else
//! could read, and beside a database they can serve.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::ffi::OsString;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use facilitator::accounts::{import, open, Accounts, AccountsError, Checks};
use facilitator::db::{DbError, FILE};
use facilitator::watch::Birthdays;
use pay_core::datadir::{DataDir, DataDirError};
use rusqlite::Connection;
use zcash_client_backend::data_api::AccountBirthday;
use zcash_watch::{
    AccountKeys, BirthdaySource, ChainSource, Found, ImportError, SourceError, Wallet, WalletError,
    WalletScan, WALLET_FILE,
};

mod world;

use world::support::{birthday, blocks, key, key_text, put, scan, HEIGHT};
use world::{world, World};

/// The keys of the shops in a [`World`].
const HOSTED: u8 = 1;
const EVIDENCE: u8 = 2;

/// Held while a test starts a command or holds a directory; `restored_command.rs` says why.
static STARTS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// A server that says what a test sets, and counts the questions for a state.
struct Server {
    tip: u32,
    /// The answers to the questions for a state, in order; then there is none.
    states: Mutex<Vec<AccountBirthday>>,
    asked: Mutex<u32>,
}

impl Server {
    fn with(tip: u32, states: Vec<AccountBirthday>) -> Self {
        Self {
            tip,
            states: Mutex::new(states),
            asked: Mutex::new(0),
        }
    }

    fn at(tip: u32) -> Self {
        Self::with(tip, vec![birthday(HEIGHT)])
    }

    fn asked(&self) -> u32 {
        *self.asked.lock().unwrap()
    }
}

impl ChainSource for Server {
    async fn tip(&self) -> Result<u32, SourceError> {
        *self.asked.lock().unwrap() += 1;
        Ok(self.tip)
    }
    async fn transaction(&self, _: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        Err(SourceError::Unavailable)
    }
    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        Err(SourceError::Unavailable)
    }
}

impl BirthdaySource for Server {
    async fn birthday(&self, _: u32) -> Result<AccountBirthday, SourceError> {
        *self.asked.lock().unwrap() += 1;
        let mut states = self.states.lock().unwrap();
        if states.is_empty() {
            return Err(SourceError::Unavailable);
        }
        Ok(states.remove(0))
    }
}

fn private(path: &Path) {
    std::fs::create_dir(path).unwrap();
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o700)).unwrap();
}

/// A folder as `bootstrap keys` makes it.
fn folder(top: &Path, height: &str) -> PathBuf {
    let path = top.join("keys");
    private(&path);
    for (name, text) in [
        ("hosted.ufvk", key_text(HOSTED)),
        ("evidence.ufvk", key_text(EVIDENCE)),
        ("birthday", height.to_owned()),
    ] {
        put(&path.join(name), format!("{text}\n").as_bytes(), 0o600);
    }
    path
}

fn check(seed: u8) -> OsString {
    key(seed).address(0).unwrap().text.into()
}

fn checks() -> Checks {
    Checks {
        hosted: check(HOSTED),
        evidence: check(EVIDENCE),
        birthday: "4200000".into(),
    }
}

/// A private folder with an empty data directory in it, and the accounts of a good folder.
struct Place {
    tmp: tempfile::TempDir,
    data: PathBuf,
}

fn place() -> Place {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    private(&data);
    Place { tmp, data }
}

fn accounts(height: u32) -> Accounts {
    let tmp = tempfile::tempdir().unwrap();
    let height = height.to_string();
    let checks = Checks {
        birthday: height.clone().into(),
        ..checks()
    };
    Accounts::read(&folder(tmp.path(), &height), &checks).unwrap()
}

async fn into(data: &Path, height: u32, server: &Server) -> Result<Vec<u32>, AccountsError> {
    import(data, &accounts(height), server).await
}

/// The birthday of each account of the wallet that has the key it should have.
fn wallet(data: &Path) -> [Option<u32>; 2] {
    let dir = Arc::new(DataDir::open(data).unwrap());
    let wallet = Wallet::open(&dir).unwrap();
    [(0, HOSTED), (1, EVIDENCE)].map(|(account, seed)| {
        let there = wallet.viewing_key(account).unwrap()?;
        assert!(there.is(&key(seed)), "account {account}");
        wallet.birthday(account).unwrap()
    })
}

/// A data directory with a database that nothing holds, after `change`.
fn with_database(change: impl FnOnce(&mut World)) -> tempfile::TempDir {
    let mut world = world();
    change(&mut world);
    let World { tmp, .. } = world;
    tmp
}

#[tokio::test]
async fn both_accounts_are_imported_from_one_answer_and_once() {
    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    // A second answer would be another one.
    let server = Server::with(HEIGHT + 100, vec![birthday(HEIGHT), birthday(HEIGHT - 1)]);
    assert_eq!(into(&data, HEIGHT, &server).await.unwrap(), [0, 1]);
    assert_eq!(server.asked(), 2, "one tip and one state");
    assert_eq!(wallet(&data), [Some(HEIGHT); 2]);
    // All there: nothing to do, and no server is needed.
    let gone = Server::with(0, Vec::new());
    assert!(into(&data, HEIGHT, &gone).await.unwrap().is_empty());
    assert_eq!(gone.asked(), 0);
}

#[tokio::test]
async fn a_run_that_stopped_between_the_accounts_can_be_repeated() {
    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    {
        let dir = Arc::new(DataDir::open(&data).unwrap());
        let mut wallet = Wallet::open(&dir).unwrap();
        wallet.import(0, &key(HOSTED), &birthday(HEIGHT)).unwrap();
    }
    let done = into(&data, HEIGHT, &Server::at(HEIGHT + 100)).await;
    assert_eq!(done.unwrap(), [1]);
    assert_eq!(wallet(&data), [Some(HEIGHT); 2]);
}

#[tokio::test]
async fn a_failed_question_leaves_no_account_and_can_be_repeated() {
    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    let failed = into(&data, HEIGHT, &Server::with(HEIGHT + 100, Vec::new())).await;
    assert!(matches!(
        failed,
        Err(AccountsError::Import(ImportError::Source(_)))
    ));
    assert_eq!(wallet(&data), [None; 2]);
    // The state of another block than the one asked for.
    let other = Server::with(HEIGHT + 100, vec![birthday(HEIGHT + 1)]);
    let failed = into(&data, HEIGHT, &other).await;
    assert!(matches!(
        failed,
        Err(AccountsError::Import(ImportError::OtherState))
    ));
    assert_eq!(wallet(&data), [None; 2]);
    into(&data, HEIGHT, &Server::at(HEIGHT + 100))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_birthday_near_the_tip_is_refused() {
    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    for tip in [0, 99, HEIGHT - 1, HEIGHT, HEIGHT + 99] {
        let refused = into(&data, HEIGHT, &Server::at(tip)).await;
        assert!(
            matches!(
                refused,
                Err(AccountsError::Import(ImportError::TooRecent { .. }))
            ),
            "{tip}"
        );
        assert_eq!(wallet(&data), [None; 2]);
    }
    into(&data, HEIGHT, &Server::at(HEIGHT + 100))
        .await
        .unwrap();
}

#[tokio::test]
async fn an_account_with_another_key_or_birthday_stops_both() {
    let _alone = STARTS.lock().await;
    for (account, seed, height) in [(1, 9, HEIGHT), (0, 9, HEIGHT), (1, EVIDENCE, HEIGHT - 5)] {
        let Place { tmp: _tmp, data } = place();
        {
            let dir = Arc::new(DataDir::open(&data).unwrap());
            let mut wallet = Wallet::open(&dir).unwrap();
            wallet
                .import(account, &key(seed), &birthday(height))
                .unwrap();
        }
        let server = Server::at(HEIGHT + 100);
        let refused = into(&data, HEIGHT, &server).await.unwrap_err();
        assert!(matches!(refused, AccountsError::Started(_)), "{refused}");
        assert!(refused.to_string().contains(WALLET_FILE));
        assert_eq!(server.asked(), 0);
        let dir = Arc::new(DataDir::open(&data).unwrap());
        let wallet = Wallet::open(&dir).unwrap();
        assert!(wallet.viewing_key(1 - account).unwrap().is_none());
    }
}

#[tokio::test]
async fn a_birthday_above_the_oldest_invoice_is_refused() {
    let _alone = STARTS.lock().await;
    // The other invoice is above both birthdays.
    let tmp = with_database(|world| {
        world.issue(0, HEIGHT + 50);
        world.issue(1, HEIGHT);
    });
    let above = Server::with(HEIGHT + 200, vec![birthday(HEIGHT + 1)]);
    let refused = into(tmp.path(), HEIGHT + 1, &above).await;
    let Err(AccountsError::AboveInvoice {
        invoice: HEIGHT, ..
    }) = refused
    else {
        panic!("{refused:?}");
    };
    assert!(!tmp.path().join(WALLET_FILE).exists());
    into(tmp.path(), HEIGHT, &Server::at(HEIGHT + 200))
        .await
        .unwrap();
}

/// What the database took from a wallet is never told to a new one.
#[tokio::test]
async fn a_new_wallet_beside_a_database_that_followed_one_is_refused() {
    let _alone = STARTS.lock().await;
    let followed = [
        "UPDATE scan SET scanned_height = 5, decided_height = 5, tip = 5, tip_read_at_ms = 5",
        "INSERT INTO listed (txid, height) VALUES (zeroblob(32), 5)",
        "INSERT INTO detection VALUES (zeroblob(32), 5, 1)",
        "INSERT INTO payment (invoice_id, txid, value_zat, place, seen_mined, reading) \
            VALUES (1, zeroblob(32), 1, 'gone', 1, 1)",
        "INSERT INTO review (invoice_id, reason, received_zat) VALUES (1, 'any', 1)",
        "INSERT INTO reported (txid, pool, action, reason, at_ms) \
            VALUES (zeroblob(32), 'orchard', 0, 'any', 1)",
    ];
    for change in followed {
        let tmp = with_database(|world| {
            world.issue(0, HEIGHT);
            world.change(change);
        });
        let server = Server::at(HEIGHT + 100);
        let refused = into(tmp.path(), HEIGHT, &server).await;
        assert!(
            matches!(refused, Err(AccountsError::WalletLost)),
            "{change}"
        );
        assert!(!tmp.path().join(WALLET_FILE).exists(), "no wallet is made");
        // The same with a wallet that is there and has no hosted account.
        {
            let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
            let mut wallet = Wallet::open(&dir).unwrap();
            wallet.import(1, &key(EVIDENCE), &birthday(HEIGHT)).unwrap();
        }
        let refused = into(tmp.path(), HEIGHT, &server).await;
        assert!(
            matches!(refused, Err(AccountsError::WalletLost)),
            "{change}"
        );
        assert_eq!(server.asked(), 0);
        assert_eq!(wallet(tmp.path()), [None, Some(HEIGHT)]);
    }
    // Both accounts are there, in a wallet that never followed the chain.
    let tmp = with_database(|world| world.change(followed[0]));
    {
        let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
        let mut wallet = Wallet::open(&dir).unwrap();
        for (account, seed) in [(0, HOSTED), (1, EVIDENCE)] {
            wallet
                .import(account, &key(seed), &birthday(HEIGHT))
                .unwrap();
        }
    }
    let refused = into(tmp.path(), HEIGHT, &Server::at(HEIGHT + 100)).await;
    assert!(matches!(refused, Err(AccountsError::WalletLost)));
    // A database that followed nothing yet.
    let tmp = with_database(|_| {});
    into(tmp.path(), HEIGHT, &Server::at(HEIGHT + 100))
        .await
        .unwrap();
}

/// Another account would send the wallet back to its birthday.
#[tokio::test]
async fn no_account_is_added_to_a_wallet_that_the_database_followed() {
    let _alone = STARTS.lock().await;
    for (whole, height) in [(false, HEIGHT + 4), (true, HEIGHT + 4)] {
        let tmp = with_database(|world| {
            world.issue(0, HEIGHT);
            world.change("UPDATE scan SET scanned_height = 5, decided_height = 5, tip = 5, tip_read_at_ms = 5");
        });
        let scanned = || {
            let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
            Wallet::open(&dir).unwrap().fully_scanned().unwrap()
        };
        {
            let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
            let mut wallet = Wallet::open(&dir).unwrap();
            wallet.import(0, &key(HOSTED), &birthday(HEIGHT)).unwrap();
            if whole {
                wallet.import(1, &key(EVIDENCE), &birthday(HEIGHT)).unwrap();
            }
            scan(&mut wallet, &blocks(HEIGHT, &[&[], &[], &[], &[], &[]]));
        }
        assert_eq!(scanned(), Some(height));
        let server = Server::at(HEIGHT + 200);
        let done = into(tmp.path(), HEIGHT, &server).await;
        if whole {
            assert!(done.unwrap().is_empty());
        } else {
            assert!(matches!(done, Err(AccountsError::WalletLost)));
        }
        assert_eq!(server.asked(), 0);
        assert_eq!(scanned(), Some(height));
    }
}

/// The wallet alone decides which payments are seen.
#[tokio::test]
async fn keys_that_do_not_give_the_address_of_a_shop_are_refused() {
    let _alone = STARTS.lock().await;
    // The shop 3 is of the evidence account.
    for (hosted, evidence, shop) in [(9, EVIDENCE, "shop-1"), (HOSTED, 9, "shop-3")] {
        let tmp = with_database(|_| {});
        let keys = tempfile::tempdir().unwrap();
        let path = folder(keys.path(), &HEIGHT.to_string());
        for (name, seed) in [("hosted.ufvk", hosted), ("evidence.ufvk", evidence)] {
            put(&path.join(name), key_text(seed).as_bytes(), 0o600);
        }
        let checks = Checks {
            hosted: check(hosted),
            evidence: check(evidence),
            birthday: HEIGHT.to_string().into(),
        };
        let accounts = Accounts::read(&path, &checks).unwrap();
        let server = Server::at(HEIGHT + 100);
        let refused = import(tmp.path(), &accounts, &server).await;
        let Err(AccountsError::OtherShop(named)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(named, shop);
        assert_eq!(server.asked(), 0);
        assert!(!tmp.path().join(WALLET_FILE).exists());
    }
}

#[tokio::test]
async fn a_directory_in_use_is_refused() {
    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    let held = DataDir::open(&data).unwrap();
    let refused = into(&data, HEIGHT, &Server::at(HEIGHT + 100)).await;
    assert!(matches!(refused, Err(AccountsError::DataDir(_))));
    drop(held);
    assert!(std::fs::read_dir(&data).unwrap().next().is_none());
}

#[tokio::test]
async fn a_state_that_does_not_fit_the_wallet_names_the_way_out() {
    use zcash_client_backend::data_api::chain::ChainState;
    use zcash_primitives::block::BlockHash;
    use zcash_protocol::consensus::BlockHeight;

    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    {
        let dir = Arc::new(DataDir::open(&data).unwrap());
        let mut wallet = Wallet::open(&dir).unwrap();
        let mut sizes = birthday(HEIGHT).prior_chain_state().clone();
        let mut tree = sizes.final_orchard_tree().clone();
        assert!(tree.append(orchard::tree::MerkleHashOrchard::from_bytes(&[0; 32]).unwrap()));
        sizes = ChainState::new(
            BlockHeight::from_u32(HEIGHT - 1),
            BlockHash(sizes.block_hash().0),
            sizes.final_sapling_tree().clone(),
            tree,
            sizes.final_ironwood_tree().clone(),
        );
        let other = AccountBirthday::from_parts(sizes, None);
        wallet.import(0, &key(HOSTED), &other).unwrap();
    }
    let refused = into(&data, HEIGHT, &Server::at(HEIGHT + 100)).await;
    let Err(AccountsError::Started(ImportError::Wallet(
        WalletError::FirstState(_) | WalletError::NoteTree(_),
    ))) = refused
    else {
        panic!("{refused:?}");
    };
}

#[test]
fn only_the_whole_folder_of_the_operator_is_read() {
    let good = || {
        let tmp = tempfile::tempdir().unwrap();
        let path = folder(tmp.path(), "4200000");
        (tmp, path)
    };
    let (_tmp, path) = good();
    assert_eq!(
        Accounts::read(&path, &checks()).unwrap().birthday(),
        4_200_000
    );

    // Any part of the three files, and one more.
    let names = ["hosted.ufvk", "evidence.ufvk", "birthday"];
    for kept in 0..7 {
        let (_tmp, path) = good();
        for (bit, name) in names.iter().enumerate() {
            if kept & (1 << bit) == 0 {
                std::fs::remove_file(path.join(name)).unwrap();
            }
        }
        let refused = Accounts::read(&path, &checks()).err();
        assert!(matches!(refused, Some(AccountsError::Files)), "{kept}");
    }
    for more in ["seed", ".hidden", "birthday~"] {
        let (_tmp, path) = good();
        put(&path.join(more), b"x", 0o600);
        let refused = Accounts::read(&path, &checks()).err();
        assert!(matches!(refused, Some(AccountsError::Files)), "{more}");
    }

    // Others can read the folder or a file, or the folder or a file is a link.
    let (tmp, path) = good();
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o755)).unwrap();
    assert!(Accounts::read(&path, &checks()).is_err());
    std::fs::set_permissions(&path, PermissionsExt::from_mode(0o700)).unwrap();
    symlink(&path, tmp.path().join("link")).unwrap();
    assert!(Accounts::read(&tmp.path().join("link"), &checks()).is_err());
    for name in names {
        let (tmp, path) = good();
        std::fs::set_permissions(path.join(name), PermissionsExt::from_mode(0o640)).unwrap();
        assert!(Accounts::read(&path, &checks()).is_err(), "{name}");
        std::fs::set_permissions(path.join(name), PermissionsExt::from_mode(0o600)).unwrap();
        std::fs::rename(path.join(name), tmp.path().join("moved")).unwrap();
        symlink(tmp.path().join("moved"), path.join(name)).unwrap();
        assert!(Accounts::read(&path, &checks()).is_err(), "{name}");
    }

    // A height that is not the one in the operator's note.
    for other in ["4200001", "4199999", "", "04200000", "4200000 "] {
        let (_tmp, path) = good();
        let checks = Checks {
            birthday: other.into(),
            ..checks()
        };
        let refused = Accounts::read(&path, &checks).err();
        assert!(
            matches!(refused, Some(AccountsError::OtherBirthday)),
            "{other:?}"
        );
    }

    for no in ["0", "04200000", "+1", " 1", "1\n", "x", "4294967296"] {
        let tmp = tempfile::tempdir().unwrap();
        let refused = Accounts::read(&folder(tmp.path(), no), &checks()).err();
        assert!(matches!(refused, Some(AccountsError::Birthday)), "{no:?}");
    }
}

#[test]
fn keys_that_do_not_give_the_check_addresses_are_refused() {
    let read = |hosted: OsString, evidence: OsString| {
        let tmp = tempfile::tempdir().unwrap();
        let path = folder(tmp.path(), "4200000");
        Accounts::read(
            &path,
            &Checks {
                hosted,
                evidence,
                ..checks()
            },
        )
        .err()
    };
    let not = |refused, file: &str| {
        let Some(AccountsError::Check(name)) = refused else {
            panic!("{refused:?}");
        };
        assert_eq!(name, file);
    };
    not(read(check(EVIDENCE), check(HOSTED)), "hosted.ufvk");
    not(read(check(9), check(EVIDENCE)), "hosted.ufvk");
    not(read(check(HOSTED), check(9)), "evidence.ufvk");
    not(read(check(HOSTED), check(HOSTED)), "evidence.ufvk");
    // An address a shop could have.
    let shop = key(HOSTED).address(1).unwrap().text;
    not(read(shop.into(), check(EVIDENCE)), "hosted.ufvk");
    let mut long = check(HOSTED);
    long.push(" ");
    not(read(long, check(EVIDENCE)), "hosted.ufvk");
    not(read(OsString::new(), check(EVIDENCE)), "hosted.ufvk");
}

/// Both accounts with one key would show the project's own payments as a shop's.
#[tokio::test]
async fn one_key_for_both_accounts_is_refused() {
    let _alone = STARTS.lock().await;
    let Place { tmp, data } = place();
    let path = folder(tmp.path(), "4200000");
    put(
        &path.join("evidence.ufvk"),
        key_text(HOSTED).as_bytes(),
        0o600,
    );
    let checks = Checks {
        hosted: check(HOSTED),
        evidence: check(HOSTED),
        ..checks()
    };
    let accounts = Accounts::read(&path, &checks).unwrap();
    let server = Server::at(HEIGHT + 100);
    let refused = import(&data, &accounts, &server).await;
    assert!(matches!(
        refused,
        Err(AccountsError::Import(ImportError::SameKey))
    ));
    assert_eq!(server.asked(), 0);
}

/// Runs the command, and gives whether it succeeded and all that it printed.
fn command(args: &[OsString]) -> (bool, String) {
    let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
    let out = command.arg("import-accounts").args(args).output().unwrap();
    let text = [out.stdout, out.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
    (out.status.success(), text.concat())
}

#[test]
fn the_command_prints_no_key_and_no_url_wherever_they_are_given() {
    let _alone = STARTS.blocking_lock();
    let Place { tmp, data } = place();
    let keys = folder(tmp.path(), "4200000");
    let url = tmp.path().join("url");
    // No https: refused before anything is sent.
    put(&url, b"http://marked-url.invalid/token", 0o600);
    let names = [
        "--data-dir",
        "--keys-from",
        "--lightwalletd-url-file",
        "--hosted-check",
        "--evidence-check",
        "--birthday-check",
    ];
    let good: [OsString; 6] = [
        data.clone().into(),
        keys.into(),
        url.into(),
        check(HOSTED),
        check(EVIDENCE),
        "4200000".into(),
    ];
    let args = |values: &[OsString; 6]| -> Vec<OsString> {
        let pairs = names.iter().zip(values);
        pairs.flat_map(|(n, v)| [(*n).into(), v.clone()]).collect()
    };
    let refused = |args: &[OsString]| {
        let (done, text) = command(args);
        assert!(!done, "{text}");
        for secret in ["uviewtest", "marked-url", "token"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(std::fs::read_dir(&data).unwrap().all(|entry| {
            // An empty wallet may be made before the server is asked.
            let name = entry.unwrap().file_name();
            name.to_string_lossy().starts_with(WALLET_FILE)
        }));
        text
    };
    let secrets = [key_text(HOSTED), "https://marked-url.invalid/token".into()];
    for secret in secrets.map(OsString::from) {
        for at in 0..names.len() {
            let mut values = good.clone();
            values[at] = secret.clone();
            let _ = refused(&args(&values));
        }
        for more in [vec![secret.clone()], vec!["--".into(), secret]] {
            let text = refused(&[args(&good), more].concat());
            assert!(text.contains("takes no other argument"), "{text}");
        }
    }
    // The other commands, and no command at all.
    let some = |text: &str| OsString::from(text);
    let secret = key_text(HOSTED);
    for before in [
        vec![],
        vec![some("help")],
        vec![some("help"), some("check")],
        vec![some("check")],
        vec![some("restored")],
        vec![some("restored"), some("--data-dir"), data.clone().into()],
        vec![some("clock-reset")],
        vec![
            some("clock-reset"),
            some("--data-dir"),
            data.clone().into(),
            some("--merchant-keys-dir"),
            some("x"),
        ],
        vec![
            some("check"),
            some("--settler-key-file"),
            some("x"),
            some("--bsc-rpc-url-file"),
            some("y"),
        ],
    ] {
        for secret in [secret.clone(), format!("--{secret}")] {
            // Without a command, a flag is not taken as a word: the parser names it.
            if before.is_empty() && secret.starts_with("--") {
                continue;
            }
            let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
            let out = command.args(&before).arg(&secret).output().unwrap();
            assert!(!out.status.success());
            let text = [out.stdout, out.stderr].concat();
            let text = String::from_utf8(text).unwrap();
            assert!(!text.contains("uviewtest"), "{before:?}: {text}");
            // With its options in place, only the word is wrong, and the command says so.
            if before.len() > 2 {
                assert!(text.contains("takes no other argument"), "{text}");
            }
        }
    }
    let text = refused(&args(&good));
    assert!(!text.contains("takes no other argument"), "{text}");
    assert_eq!(wallet(&data), [None; 2]);
}

/// The database of the service is not changed by a refusal.
#[tokio::test]
async fn a_refusal_changes_nothing_in_the_database() {
    let _alone = STARTS.lock().await;
    let tmp = with_database(|world| {
        world.issue(0, HEIGHT);
    });
    let rows = || {
        let raw = Connection::open(tmp.path().join(FILE)).unwrap();
        let sql = "SELECT count(*), max(issued_height) FROM invoice";
        let row = raw.query_row(sql, [], |r| Ok((r.get(0)?, r.get(1)?)));
        row.unwrap()
    };
    let before: (i64, i64) = rows();
    let server = Server::at(HEIGHT + 1000);
    assert!(into(tmp.path(), HEIGHT + 1, &server).await.is_err());
    assert_eq!(rows(), before);
}

/// Makes the wallet file in `data` with these accounts, by number and key, scanned over `scanned` blocks.
fn make_wallet(data: &Path, accounts: &[(u32, u8)], from: u32, scanned: usize) {
    let dir = Arc::new(DataDir::open(data).unwrap());
    let mut wallet = Wallet::open(&dir).unwrap();
    for (account, seed) in accounts {
        wallet
            .import(*account, &key(*seed), &birthday(from))
            .unwrap();
    }
    if scanned > 0 {
        scan(&mut wallet, &blocks(from, &vec![&[][..]; scanned]));
    }
}

const BOTH: [(u32, u8); 2] = [(0, HOSTED), (1, EVIDENCE)];
const FOLLOWED: &str = "UPDATE scan SET scanned_height = 4200004, decided_height = 4200004, \
    tip = 4200004, tip_read_at_ms = 5";

/// Every file of a directory, with what is in it.
fn files(data: &Path) -> Vec<(OsString, Vec<u8>)> {
    let entries = std::fs::read_dir(data).unwrap().map(Result::unwrap);
    let mut files: Vec<_> = entries
        .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
        .collect();
    files.sort();
    files
}

/// The error of a start that is refused, which leaves each file as it was.
fn refused(data: &Path) -> AccountsError {
    let before = files(data);
    let error = open(data).map(drop).unwrap_err();
    assert!(files(data) == before, "{error}");
    error
}

#[tokio::test]
async fn the_service_opens_the_wallet_that_the_database_followed() {
    let _alone = STARTS.lock().await;
    // The second wallet is behind the database, as one is that comes back from its backup. The database of
    // the third followed none yet.
    for (followed, scanned) in [(true, 5), (true, 2), (false, 0)] {
        let tmp = with_database(|world| {
            world.issue(0, HEIGHT);
            if followed {
                world.change(FOLLOWED);
            }
        });
        make_wallet(tmp.path(), &BOTH, HEIGHT, scanned);
        let opened = open(tmp.path()).unwrap();
        for (account, seed) in BOTH {
            let there = opened.accounts.viewing_key(account).unwrap().unwrap();
            assert!(there.is(&key(seed)));
            assert_eq!(opened.accounts.birthday(account).unwrap(), Some(HEIGHT));
        }
        // Held for as long as the service has it.
        assert!(matches!(
            open(tmp.path()).map(drop),
            Err(AccountsError::DataDir(DataDirError::InUse))
        ));
    }
}

#[tokio::test]
async fn the_service_makes_no_database_and_no_wallet() {
    let _alone = STARTS.lock().await;
    let Place { tmp: _tmp, data } = place();
    assert!(matches!(
        refused(&data),
        AccountsError::Db(DbError::NoDatabase)
    ));
    let tmp = with_database(|_| {});
    assert!(matches!(refused(tmp.path()), AccountsError::NotImported));
    let tmp = with_database(|world| world.change(FOLLOWED));
    assert!(matches!(refused(tmp.path()), AccountsError::WalletLost));
}

/// A file that was made again says nothing about what the database took from the lost one.
#[tokio::test]
async fn the_service_does_not_start_with_another_wallet() {
    let _alone = STARTS.lock().await;
    type Of = (&'static [(u32, u8)], u32, usize);
    type Is = fn(&AccountsError) -> bool;
    let cases: [(bool, Of, Is); 6] = [
        // Both accounts, in a wallet that never followed the chain.
        (true, (&BOTH, HEIGHT, 0), |e| {
            matches!(e, AccountsError::WalletLost)
        }),
        (true, (&BOTH[..1], HEIGHT, 5), |e| {
            matches!(e, AccountsError::WalletLost)
        }),
        (false, (&BOTH[..1], HEIGHT, 5), |e| {
            matches!(e, AccountsError::NotImported)
        }),
        (false, (&BOTH[1..], HEIGHT, 0), |e| {
            matches!(e, AccountsError::NotImported)
        }),
        (true, (&BOTH, HEIGHT + 1, 5), |e| {
            matches!(
                e,
                AccountsError::AboveInvoice {
                    invoice: HEIGHT,
                    ..
                }
            )
        }),
        // The shop 3 is of the evidence account.
        (
            true,
            (&[(0, HOSTED), (1, 9)], HEIGHT, 5),
            |e| matches!(e, AccountsError::OtherShop(shop) if shop == "shop-3"),
        ),
    ];
    for (at, (followed, (accounts, from, scanned), is_it)) in cases.into_iter().enumerate() {
        let tmp = with_database(|world| {
            world.issue(0, HEIGHT);
            if followed {
                world.change(FOLLOWED);
            }
        });
        make_wallet(tmp.path(), accounts, from, scanned);
        let error = refused(tmp.path());
        assert!(is_it(&error), "{at}: {error}");
    }
}

/// A wallet that was made in two runs can have one account that begins too late.
#[tokio::test]
async fn each_account_has_to_reach_the_oldest_invoice() {
    let _alone = STARTS.lock().await;
    for late in [0, 1] {
        let tmp = with_database(|world| {
            world.issue(0, HEIGHT);
        });
        for (account, seed) in BOTH {
            let from = HEIGHT + u32::from(account == late);
            make_wallet(tmp.path(), &[(account, seed)], from, 0);
        }
        let error = refused(tmp.path());
        let is_it = matches!(
            error,
            AccountsError::AboveInvoice { birthday, invoice: HEIGHT } if birthday == HEIGHT + 1
        );
        assert!(is_it, "{late}: {error}");
    }
}
