//! A shop is registered with an address of its account and a key file of its own, or not at all, and no
//! key is printed.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::convert::Infallible;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use bsc_settle::fake::FakeSettlement;
use facilitator::api::Keys;
use facilitator::db::{Db, FILE};
use facilitator::merchant::MerchantError;
use facilitator::registration::{self, NewShop, Place, Registered, RegistrationError};
use merchant_client::mac::Key;
use pay_core::datadir::DataDir;
use pay_core::params::TESTNET;
use rand::rngs::SysRng;
use rand::{TryCryptoRng, TryRng};
use rusqlite::Connection;
use zcash_watch::{Wallet, WALLET_FILE};

mod world;

use world::support::{birthday, key, key_text, put, HEIGHT};

const HOSTED: u8 = 21;
const EVIDENCE: u8 = 22;
const PAYEE: &str = "0x00000000000000000000000000000000000A11cE";
const NOW: u64 = 1_800_000_000_000;

/// Held while a test starts a command or holds a directory; `restored_command.rs` says why.
static STARTS: Mutex<()> = Mutex::new(());

fn alone() -> MutexGuard<'static, ()> {
    STARTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A host with the two accounts imported and no shop. The first field is dropped last.
struct Host {
    data: PathBuf,
    keys: PathBuf,
    _tmp: tempfile::TempDir,
    _alone: MutexGuard<'static, ()>,
}

fn private(path: &Path) {
    std::fs::create_dir(path).unwrap();
    mode(path, 0o700);
}

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, PermissionsExt::from_mode(mode)).unwrap();
}

/// A host whose wallet has these accounts, or that has no wallet.
fn host_with(accounts: Option<&[(u32, u8)]>) -> Host {
    let alone = alone();
    let tmp = tempfile::tempdir().unwrap();
    let (data, keys) = (tmp.path().join("data"), tmp.path().join("shops"));
    private(&data);
    private(&keys);
    if let Some(accounts) = accounts {
        let mut wallet = Wallet::open(&Arc::new(DataDir::open(&data).unwrap())).unwrap();
        for (account, seed) in accounts {
            let birthday = birthday(HEIGHT);
            wallet.import(*account, &key(*seed), &birthday).unwrap();
        }
    }
    Host {
        data,
        keys,
        _tmp: tmp,
        _alone: alone,
    }
}

fn host() -> Host {
    host_with(Some(&[(0, HOSTED), (1, EVIDENCE)]))
}

fn new(name: &str) -> NewShop {
    NewShop {
        key_id: name.to_owned(),
        payee: PAYEE.to_owned(),
        open_cap: 10,
        daily_count_cap: 100,
        daily_value_cap_zat: 50_000_000,
        address: None,
        evidence: false,
    }
}

/// The same shop in the evidence account.
fn evidence(shop: NewShop) -> NewShop {
    NewShop {
        evidence: true,
        ..shop
    }
}

fn at(name: &str, address: &str) -> NewShop {
    NewShop {
        address: Some(address.to_owned()),
        ..new(name)
    }
}

/// Each number it gives has these four bytes, over and over.
struct Fixed([u8; 4]);

impl TryRng for Fixed {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        Ok(u32::from_le_bytes(self.0))
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        let [a, b, c, d] = self.0;
        Ok(u64::from_le_bytes([a, b, c, d, a, b, c, d]))
    }

    fn try_fill_bytes(&mut self, bytes: &mut [u8]) -> Result<(), Infallible> {
        for (byte, value) in bytes.iter_mut().zip(self.0.iter().cycle()) {
            *byte = *value;
        }
        Ok(())
    }
}

impl TryCryptoRng for Fixed {}

impl Host {
    /// The files of the database, for a [`Self::restore`]. None before the first shop.
    fn database(&self) -> Vec<(PathBuf, Vec<u8>)> {
        let all = std::fs::read_dir(&self.data).unwrap();
        let all = all.map(|entry| entry.unwrap().path());
        let of_it = |path: &PathBuf| {
            path.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(FILE)
        };
        all.filter(of_it)
            .map(|path| (path.clone(), std::fs::read(path).unwrap()))
            .collect()
    }

    fn restore(&self, backup: &[(PathBuf, Vec<u8>)]) {
        for (path, _) in self.database() {
            std::fs::remove_file(path).unwrap();
        }
        for (path, bytes) in backup {
            put(path, bytes, 0o600);
        }
    }

    fn place(&self) -> Place<'_> {
        Place {
            data_dir: &self.data,
            keys_dir: &self.keys,
        }
    }

    fn register_with(
        &self,
        rng: &mut impl TryCryptoRng,
        new: &NewShop,
    ) -> Result<Registered, RegistrationError> {
        registration::register::<FakeSettlement>(self.place(), &TESTNET, rng, new, NOW)
    }

    fn register(&self, new: &NewShop) -> Result<Registered, RegistrationError> {
        self.register_with(&mut SysRng, new)
    }

    fn raw(&self) -> Connection {
        Connection::open(self.data.join(FILE)).unwrap()
    }

    /// The key id, position and address of each shop, and the name and content of each key file.
    #[allow(clippy::type_complexity)]
    fn all(&self) -> (Vec<(String, u32, String)>, Vec<(OsString, Vec<u8>)>) {
        let mut shops = Vec::new();
        if self.data.join(FILE).exists() {
            let raw = self.raw();
            let sql = "SELECT key_id, diversifier_index, address FROM merchant ORDER BY id";
            let mut statement = raw.prepare(sql).unwrap();
            let rows = statement.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)));
            shops = rows.unwrap().map(Result::unwrap).collect();
        }
        let entries = std::fs::read_dir(&self.keys).unwrap().map(Result::unwrap);
        let mut files: Vec<_> = entries
            .map(|entry| (entry.file_name(), std::fs::read(entry.path()).unwrap()))
            .collect();
        files.sort();
        (shops, files)
    }

    fn loads(&self) -> bool {
        let db = Db::open(&Arc::new(DataDir::open(&self.data).unwrap())).unwrap();
        Keys::load(&db, &self.keys).is_ok()
    }

    /// Runs `merchant` with these arguments, and gives whether it succeeded and all that it printed.
    fn command(&self, args: &[OsString]) -> (bool, String) {
        let mut command = Command::new(env!("CARGO_BIN_EXE_facilitator"));
        let out = command.arg("merchant").args(args).output().unwrap();
        let text = [out.stdout, out.stderr].map(|bytes| String::from_utf8(bytes).unwrap());
        (out.status.success(), text.concat())
    }

    /// The account of each shop, in the order of the rows.
    fn accounts(&self) -> Vec<u32> {
        let raw = self.raw();
        let sql = "SELECT account FROM merchant ORDER BY id";
        let mut statement = raw.prepare(sql).unwrap();
        let rows = statement.query_map([], |r| r.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// The arguments of `register`, or of `new-key` with the first three.
    fn args(&self, name: &str) -> [(&'static str, OsString); 7] {
        [
            ("--data-dir", self.data.clone().into()),
            ("--merchant-keys-dir", self.keys.clone().into()),
            ("--key-id", name.into()),
            ("--payee", PAYEE.into()),
            ("--open-cap", "10".into()),
            ("--daily-count-cap", "100".into()),
            ("--daily-value-cap-zat", "50000000".into()),
        ]
    }
}

fn line(command: &str, pairs: &[(&'static str, OsString)]) -> Vec<OsString> {
    let pairs = pairs.iter().flat_map(|(n, v)| [(*n).into(), v.clone()]);
    std::iter::once(command.into()).chain(pairs).collect()
}

#[test]
fn a_shop_gets_an_address_of_the_hosted_account_and_a_private_key_file() {
    let host = host();
    let one = host.register(&new("shop-1")).unwrap();
    let two = host.register(&new("shop-2")).unwrap();
    assert_eq!(one.same_payee, [""; 0]);
    assert_eq!(two.same_payee, ["shop-1"]);
    let mut other = new("shop-3");
    other.payee = "0x5aAeb6053F3E94C9b9A09f33669435E7Ef1BeAed".to_owned();
    assert_eq!(host.register(&other).unwrap().same_payee, [""; 0]);
    let mut texts = Vec::new();
    for shop in [&one, &two] {
        let position = shop.shop.diversifier_index;
        assert_ne!(position, 0);
        assert_eq!(shop.shop.account, 0);
        let address = key(HOSTED).address(position).unwrap();
        assert_eq!(shop.shop.address, address.text);
        assert_eq!(shop.shop.receiver, address.receiver);
        assert_eq!(shop.shop.payee, PAYEE);
        assert_eq!(shop.key_file, host.keys.join(&shop.shop.key_id));
        let meta = std::fs::metadata(&shop.key_file).unwrap();
        assert_eq!(meta.permissions().mode() & 0o7777, 0o600);
        // As it is, without a line feed: what `merchant init` reads.
        let text = std::fs::read(&shop.key_file).unwrap();
        assert!(Key::from_hex(&text).is_ok());
        texts.push(text);
    }
    assert_ne!(one.shop.diversifier_index, two.shop.diversifier_index);
    assert_ne!(texts[0], texts[1]);
    assert!(host.loads());
}

/// The incoming viewing key of this account is meant to be published, so a shop gets there only when it is asked for.
#[test]
fn a_shop_gets_an_address_of_the_evidence_account_when_it_is_asked_for() {
    let host = host();
    let one = host.register(&evidence(new("shop-1"))).unwrap();
    let two = host.register(&new("shop-2")).unwrap();
    let three = host.register(&evidence(new("shop-3"))).unwrap();
    assert_eq!(host.accounts(), [1, 0, 1]);
    for (done, seed) in [(&one, EVIDENCE), (&two, HOSTED), (&three, EVIDENCE)] {
        let position = done.shop.diversifier_index;
        assert_ne!(position, 0);
        let address = key(seed).address(position).unwrap();
        assert_eq!(done.shop.address, address.text);
        assert_eq!(done.shop.receiver, address.receiver);
    }
    assert_ne!(one.shop.diversifier_index, three.shop.diversifier_index);
    // They are shops like any other for the owner of a payout address.
    assert_eq!(three.same_payee, ["shop-1", "shop-2"]);
    // A new key changes nothing of the account.
    let again = registration::new_key(host.place(), &mut SysRng, "shop-1").unwrap();
    assert_eq!(again.shop, one.shop);
    assert!(host.loads());
    // What the service opens at its start compares each address with the key of its own account.
    assert!(facilitator::accounts::open(&host.data).is_ok());
}

/// The keys prove which account an address is of, so the record of the operator is compared with them.
#[test]
fn a_lost_shop_comes_back_only_to_the_account_it_had() {
    let host = host();
    let backup = host.database();
    let hosted = host.register(&new("shop-1")).unwrap().shop.address;
    let shown = host
        .register(&evidence(new("shop-2")))
        .unwrap()
        .shop
        .address;
    host.restore(&backup);
    let before = host.all();
    let wrong = [
        (at("shop-1", &hosted), true, "hosted", "without"),
        (at("shop-2", &shown), false, "evidence", "with"),
    ];
    for (shop, evidence, account, option) in wrong {
        let refused = host.register(&NewShop { evidence, ..shop }).unwrap_err();
        assert!(
            matches!(refused, RegistrationError::OtherAccount { .. }),
            "{refused:?}"
        );
        let text = refused.to_string();
        for part in [
            format!("an address of the {account} account"),
            format!("again {option} --evidence"),
        ] {
            assert!(text.contains(&part), "{text}");
        }
        assert!(!text.contains("utest"), "{text}");
    }
    assert_eq!(host.all(), before);
    host.register(&at("shop-1", &hosted)).unwrap();
    let back = host.register(&evidence(at("shop-2", &shown))).unwrap();
    assert_eq!(back.shop.address, shown);
    assert_eq!(host.accounts(), [0, 1]);

    // The check address of either account is of no shop, whatever the option says.
    for (seed, asked) in [(HOSTED, false), (EVIDENCE, true)] {
        let check = key(seed).address(0).unwrap().text;
        let evidence = asked;
        let shop = at("shop-3", &check);
        let refused = host.register(&NewShop { evidence, ..shop });
        assert!(matches!(
            refused,
            Err(RegistrationError::Merchant(MerchantError::CheckAddress))
        ));
    }
}

#[test]
fn the_same_shop_twice_changes_nothing() {
    let host = host();
    host.register(&new("shop-1")).unwrap();
    let before = host.all();
    let again = host.register(&new("shop-1"));
    assert!(matches!(
        again,
        Err(RegistrationError::Merchant(MerchantError::Taken))
    ));
    // Neither does an address that a shop has.
    let taken = host.register(&at("shop-2", &before.0[0].2));
    assert!(matches!(
        taken,
        Err(RegistrationError::Merchant(MerchantError::Taken))
    ));
    assert_eq!(host.all(), before);
}

#[test]
fn a_generator_that_does_not_work_gives_no_shop() {
    let host = host();
    // Both give a key that is refused.
    for bytes in [[0; 4], [0x11; 4]] {
        let refused = host.register_with(&mut Fixed(bytes), &new("shop-1"));
        assert!(matches!(refused, Err(RegistrationError::Generator)));
    }
    assert_eq!(host.all(), (Vec::new(), Vec::new()));
    // The position is the number the generator gave. One that is counted would give the address of a
    // shop that a restore lost to the next shop.
    let done = host.register_with(&mut Fixed([7, 0, 0, 0]), &new("shop-1"));
    assert_eq!(done.unwrap().shop.diversifier_index, 7);
}

#[test]
fn a_lost_shop_gets_its_address_back_and_a_new_key() {
    let host = host();
    let backup = host.database();
    let lost = host.register(&new("shop-1")).unwrap();
    let old = std::fs::read(&lost.key_file).unwrap();
    host.restore(&backup);

    // Without the address it would be another shop with the old name.
    let refused = host.register(&new("shop-1")).unwrap_err();
    assert!(matches!(&refused, RegistrationError::KeyExists(name) if name == "shop-1"));
    let text = refused.to_string();
    assert!(
        text.contains("--address") && text.contains("earlier run"),
        "{text}"
    );
    assert_eq!(std::fs::read(&lost.key_file).unwrap(), old);
    assert!(host.all().0.is_empty());

    let back = host.register(&at("shop-1", &lost.shop.address)).unwrap();
    // Also here: the database can be a new one, made because the backup was not copied in.
    assert_eq!(back.notes.len(), 2);
    assert!(back.notes[1].contains("no other shop"));
    assert_eq!(back.shop.address, lost.shop.address);
    assert_eq!(back.shop.diversifier_index, lost.shop.diversifier_index);
    assert_ne!(std::fs::read(&back.key_file).unwrap(), old);
    assert_eq!(host.all().1.len(), 1);
    assert!(host.loads());

    // Another directory than the one of before has no old key, and the operator is told.
    host.restore(&backup);
    std::fs::remove_file(&lost.key_file).unwrap();
    let back = host.register(&at("shop-1", &lost.shop.address)).unwrap();
    assert!(back.notes[1].contains("--merchant-keys-dir"));
}

#[test]
fn an_address_that_no_shop_can_have_had_is_refused() {
    let host = host();
    let text = |seed, position| key(seed).address(position).unwrap().text;
    let check = host.register(&at("shop-1", &text(HOSTED, 0)));
    assert!(matches!(
        check,
        Err(RegistrationError::Merchant(MerchantError::CheckAddress))
    ));
    let others = [text(9, 7), String::new(), key_text(HOSTED)];
    for address in others {
        for shop in [at("shop-1", &address), evidence(at("shop-1", &address))] {
            let refused = host.register(&shop).unwrap_err();
            assert!(matches!(refused, RegistrationError::Address(_)));
            assert!(address.is_empty() || !refused.to_string().contains(&address));
        }
    }
    assert_eq!(host.all(), (Vec::new(), Vec::new()));
}

#[test]
fn a_host_that_is_not_ready_is_refused_and_not_changed() {
    let no_wallet = host_with(None);
    let refused = no_wallet.register(&new("shop-1"));
    assert!(matches!(refused, Err(RegistrationError::NoWallet)));
    assert!(!no_wallet.data.join(WALLET_FILE).exists());
    assert!(!no_wallet.data.join(FILE).exists());
    drop(no_wallet);

    // Without the one account no shop gets the other.
    let (first, second) = (new("shop-1"), evidence(new("shop-1")));
    for (there, shop) in [((1, EVIDENCE), first), ((0, HOSTED), second)] {
        let no_account = host_with(Some(&[there]));
        let refused = no_account.register(&shop);
        assert!(matches!(refused, Err(RegistrationError::NoAccount)));
        assert!(!no_account.data.join(FILE).exists());
    }

    let host = host();
    // The directory of the keys, open to others or not there.
    mode(&host.keys, 0o755);
    let refused = host.register(&new("shop-1"));
    assert!(matches!(refused, Err(RegistrationError::KeysDir(_))));
    mode(&host.keys, 0o700);
    let mut place = host.place();
    let gone = host.keys.join("gone");
    place.keys_dir = &gone;
    let shop = new("shop-1");
    let refused =
        registration::register::<FakeSettlement>(place, &TESTNET, &mut SysRng, &shop, NOW);
    assert!(matches!(refused, Err(RegistrationError::KeysDir(_))));
    // A name that is no name, before it is a part of a path.
    for name in ["../shop", "", "shop/1", &"0a".repeat(32)] {
        let refused = host.register(&new(name)).unwrap_err();
        assert!(matches!(
            refused,
            RegistrationError::Merchant(MerchantError::KeyId)
        ));
        let refused = registration::new_key(host.place(), &mut SysRng, name).unwrap_err();
        assert!(matches!(
            refused,
            RegistrationError::Merchant(MerchantError::KeyId)
        ));
    }
    // A new key makes no database, as in a directory that is not the one of the service.
    let refused = registration::new_key(host.place(), &mut SysRng, "shop-1");
    assert!(matches!(refused, Err(RegistrationError::Db(_))));
    assert!(!host.data.join(FILE).exists());
    // While the service runs.
    let running = DataDir::open(&host.data).unwrap();
    let refused = host.register(&new("shop-1"));
    assert!(matches!(refused, Err(RegistrationError::DataDir(_))));
    drop(running);
    assert_eq!(host.all(), (Vec::new(), Vec::new()));
}

#[test]
fn a_wrong_payee_or_limit_leaves_no_key_file() {
    let host = host();
    let changes: [fn(&mut NewShop); 4] = [
        |shop| shop.payee = PAYEE.to_lowercase(),
        |shop| shop.payee = PAYEE.replace('E', "e"),
        |shop| shop.open_cap = 0,
        |shop| shop.daily_value_cap_zat = u64::MAX,
    ];
    for change in changes {
        let mut shop = new("shop-1");
        change(&mut shop);
        let refused = host.register(&shop);
        assert!(matches!(refused, Err(RegistrationError::Merchant(_))));
    }
    assert_eq!(host.all(), (Vec::new(), Vec::new()));
}

/// The row is written and the file too, and the transaction does not end: neither is left.
#[test]
fn a_transaction_that_does_not_end_leaves_neither_row_nor_file() {
    let host = host();
    host.register(&new("shop-1")).unwrap();
    let before = host.all();
    host.raw()
        .execute_batch(
            "CREATE TABLE parent (id INTEGER PRIMARY KEY);
             CREATE TABLE child (id INTEGER REFERENCES parent (id) DEFERRABLE INITIALLY DEFERRED);
             CREATE TRIGGER at_the_end AFTER INSERT ON merchant
             BEGIN INSERT INTO child VALUES (1); END;",
        )
        .unwrap();
    let refused = host.register(&new("shop-2"));
    assert!(
        matches!(refused, Err(RegistrationError::Db(_))),
        "{refused:?}"
    );
    assert_eq!(host.all(), before);
}

#[test]
fn a_new_key_replaces_the_one_of_a_shop() {
    let host = host();
    let shop = host.register(&new("shop-1")).unwrap();
    let old = std::fs::read(&shop.key_file).unwrap();
    let same = registration::new_key(host.place(), &mut SysRng, "shop-1").unwrap();
    // The note is of the first registration.
    assert!(!shop.notes.is_empty() && same.notes.is_empty());
    assert_eq!((&same.shop, &same.key_file), (&shop.shop, &shop.key_file));
    let text = std::fs::read(&shop.key_file).unwrap();
    assert_ne!(text, old);
    assert!(Key::from_hex(&text).is_ok());
    // Also when the file is gone.
    std::fs::remove_file(&shop.key_file).unwrap();
    let again = registration::new_key(host.place(), &mut SysRng, "shop-1").unwrap();
    assert!(again.notes[0].contains("--merchant-keys-dir"));
    assert!(host.loads());
    // Whether the file was changed is not known to whoever reads the error, so it says what to do.
    std::fs::create_dir(host.keys.join("shop-1.new")).unwrap();
    let stopped = registration::new_key(host.place(), &mut SysRng, "shop-1").unwrap_err();
    assert!(matches!(stopped, RegistrationError::NotReplaced(_)));
    assert!(stopped.to_string().contains("again"), "{stopped}");
    std::fs::remove_dir(host.keys.join("shop-1.new")).unwrap();

    let before = host.all();
    let nobody = registration::new_key(host.place(), &mut SysRng, "shop-2");
    assert!(matches!(nobody, Err(RegistrationError::NoShop)));
    assert_eq!(host.all(), before);
}

/// With the wallet of another service the new shop would get an address whose payments this one loses.
#[test]
fn a_wallet_that_does_not_give_the_shops_of_the_database_is_refused() {
    let theirs = host_with(Some(&[(0, 9), (1, EVIDENCE)]));
    let bytes = std::fs::read(theirs.data.join(WALLET_FILE)).unwrap();
    drop(theirs);
    let host = host();
    host.register(&new("shop-1")).unwrap();
    let before = host.all();
    for entry in std::fs::read_dir(&host.data).unwrap().map(Result::unwrap) {
        if entry.file_name().to_string_lossy().starts_with(WALLET_FILE) {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    put(&host.data.join(WALLET_FILE), &bytes, 0o600);
    let address = key(9).address(7).unwrap().text;
    for shop in [new("shop-2"), at("shop-2", &address)] {
        let refused = host.register(&shop);
        assert!(
            matches!(&refused, Err(RegistrationError::OtherShop(name)) if name == "shop-1"),
            "{refused:?}"
        );
    }
    assert_eq!(host.all(), before);
}

/// A run that was refused can have made the database: the next one still says that it had no shop.
#[test]
fn a_shop_in_a_database_without_another_comes_with_a_note() {
    let host = host();
    let mut wrong = new("shop-1");
    wrong.open_cap = 0;
    host.register(&wrong).unwrap_err();
    let first = host.register(&new("shop-1")).unwrap();
    assert!(first.notes[0].contains("no other shop"));
    assert!(host.register(&new("shop-2")).unwrap().notes.is_empty());
}

/// All that the commands print, and no more: nothing to run, and no key.
#[test]
fn the_commands_print_what_the_operator_writes_down() {
    let host = host();
    // `more` is the lines that not every run prints.
    let expected_in = |account: &str, done: &str, name: &str, more: &str| {
        let (shops, files) = host.all();
        let shop = shops.iter().find(|shop| shop.0 == name).unwrap();
        for (_, key) in files {
            assert_eq!(key.len(), 64);
        }
        let file = host.keys.join(name);
        format!(
            "shop {done}: {name}\n\
            Zcash address: {}\n\
            account: {account}\n\
            API key file: {}\n\
            payout address, for comparison only: {PAYEE}\n\
            {more}\
            The service knows this from its next start on. Before it pays the shop, the owner of the \
            payout contract registers the payout address that the shop gave them, on another \
            machine: contracts/README.md, \"Deploy and register\".\n",
            shop.2,
            file.display()
        )
    };
    let expected = |done: &str, name: &str, more: &str| expected_in("hosted", done, name, more);
    let done = host.command(&line("register", &host.args("shop-1")));
    let first =
        "note: there was no other shop in the database. If this is not the first shop of the \
        service, do not start it: restore the database first\n";
    assert_eq!(done, (true, expected("registered", "shop-1", first)));
    let backup = host.database();
    let done = host.command(&line("register", &host.args("shop-2")));
    let warning = "warning: also the payout address of shop-1\n";
    assert_eq!(done, (true, expected("registered", "shop-2", warning)));
    let done = host.command(&line("new-key", &host.args("shop-2")[..3]));
    let text = expected("given a new API key", "shop-2", warning);
    assert_eq!(done, (true, text));

    // The shop that a restore lost, through the option.
    let address = host.all().0[1].2.clone();
    host.restore(&backup);
    let mut args = host.args("shop-2").to_vec();
    args.push(("--address", address.clone().into()));
    let done = host.command(&line("register", &args));
    let compare = format!(
        "{warning}note: compare the key id, the Zcash address, the payout address and the limits you \
        gave with your own record before the service starts. If one differs, do not start it: \
        restore the database again\n"
    );
    assert_eq!(done, (true, expected("registered", "shop-2", &compare)));
    assert_eq!(host.all().0[1].2, address);

    // A shop of the evidence account, whose line is there before its first payment and later.
    let account = "evidence, whose incoming viewing key is meant to be published";
    let warning = "warning: also the payout address of shop-1, shop-2\n";
    let flag = [OsString::from("--evidence")];
    let args = [&line("register", &host.args("shop-3"))[..], &flag].concat();
    let done = host.command(&args);
    let text = expected_in(account, "registered", "shop-3", warning);
    assert_eq!(done, (true, text));
    let done = host.command(&line("new-key", &host.args("shop-3")[..3]));
    let text = expected_in(account, "given a new API key", "shop-3", warning);
    assert_eq!(done, (true, text));
    assert_eq!(host.accounts(), [0, 0, 1]);
}

/// But for the value of `--help` or `--version`, which the help of the program warns of.
#[test]
fn no_command_prints_a_key_wherever_it_is_given() {
    let host = host();
    let put_there = "7e".repeat(32);
    put(&host.keys.join("shop-1"), put_there.as_bytes(), 0o600);
    let before = host.all();
    let refused = |args: &[OsString]| {
        let (done, text) = host.command(args);
        assert!(!done, "{text}");
        for secret in [&put_there, "uviewtest"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert_eq!(host.all(), before);
        text
    };
    // The file that is there is not used, not changed and not printed.
    let good = host.args("shop-1").to_vec();
    assert!(refused(&line("register", &good)).contains("--address"));
    let not_text = OsString::from_vec([put_there.as_bytes(), &[0xff]].concat());
    for secret in [put_there.clone().into(), key_text(HOSTED).into(), not_text] {
        let mut all = good.clone();
        all.push(("--address", OsString::new()));
        for (command, pairs) in [("register", &all[..]), ("new-key", &good[..3])] {
            for at in 0..pairs.len() {
                let mut pairs = pairs.to_vec();
                pairs[at].1 = secret.clone();
                let _ = refused(&line(command, &pairs));
            }
        }
        for (command, pairs) in [("register", &good[..]), ("new-key", &good[..3])] {
            for more in [vec![secret.clone()], vec!["--".into(), secret.clone()]] {
                let text = refused(&[line(command, pairs), more].concat());
                assert!(text.contains("takes no other argument"), "{text}");
            }
        }
        // The option that takes no value.
        let mut value = OsString::from("--evidence=");
        value.push(&secret);
        let _ = refused(&[line("register", &good), vec![value]].concat());
        // A word that is not text is refused before the command sees it.
        let is_text = secret.to_str().is_some();
        let text = refused(&[secret]);
        assert!(!is_text || text.contains("register and new-key"), "{text}");
    }
}
