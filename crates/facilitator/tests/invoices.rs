//! Issuing and finding invoices (`spec/v1.md` rules S1, S2, S4 and section 2.6), with the database
//! on disk in a data directory and the settlement adapter of the tests.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeSet;
use std::convert::Infallible;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::Arc;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::db::{Db, DbError, Settings, FILE};
use facilitator::invoice::{self, Invoice, InvoiceError, IssuedAt, NewInvoice};
use facilitator::merchant::{self, MerchantError, MerchantId, NewMerchant};
use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::params::{ChainParams, TESTNET};
use pay_core::rate::Rate;
use pay_core::settlement::{Payout, Settlement};
use rand::rngs::SysRng;
use rand::{TryCryptoRng, TryRng};
use rusqlite::Connection;

mod world;

use world::{EveryAccount, Said};

const CONTRACT: &str = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
const LATER_CONTRACT: &str = "0x7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a7a";
const PAYEE: &str = "0x00000000000000000000000000000000000A11cE";
const AT: IssuedAt = IssuedAt {
    height: 3_000_000,
    now_ms: 1_800_000_000_000,
};

struct Shop {
    tmp: tempfile::TempDir,
    dir: Arc<DataDir>,
    db: Db,
    chain: FakeSettlement,
    merchant: MerchantId,
}

/// A directory as the operator makes it: of this user, mode 0700.
fn data_dir() -> (tempfile::TempDir, Arc<DataDir>) {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
    (tmp, dir)
}

fn chain(contract: &str) -> FakeSettlement {
    let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
    FakeSettlement::new(id, contract.parse().unwrap(), 100)
}

fn new_merchant(n: u32) -> NewMerchant {
    NewMerchant {
        key_id: format!("shop-{n}"),
        account: n % 2,
        diversifier_index: world::FIRST + n / 2,
        payee: PAYEE.to_owned(),
        open_cap: 10,
        daily_count_cap: 100,
        daily_value_cap_zat: 50_000_000,
    }
}

fn shop() -> Shop {
    let (tmp, dir) = data_dir();
    let db = Db::open(&dir).unwrap();
    let merchant = register(&db, &new_merchant(1)).unwrap();
    let chain = chain(CONTRACT);
    Shop {
        tmp,
        dir,
        db,
        chain,
        merchant,
    }
}

fn register(db: &Db, new: &NewMerchant) -> Result<MerchantId, MerchantError> {
    merchant::register::<FakeSettlement>(db, &TESTNET, &EveryAccount, new, AT.now_ms)
}

impl Shop {
    fn asks(&self, amount_zat: u64) -> NewInvoice {
        NewInvoice {
            merchant: self.merchant,
            request_digest: [7; 32],
            amount_zat,
        }
    }

    fn issue_with<R: TryCryptoRng>(
        &mut self,
        params: &ChainParams,
        rng: &mut R,
        amount_zat: u64,
    ) -> Result<Invoice, InvoiceError> {
        let new = self.asks(amount_zat);
        invoice::issue(&mut self.db, params, &self.chain, rng, AT, &new)
    }

    fn issue(&mut self, amount_zat: u64) -> Invoice {
        self.issue_with(&TESTNET, &mut SysRng, amount_zat).unwrap()
    }

    /// A connection of the test's own, to read and to try what the service never does.
    fn raw(&self) -> Connection {
        Connection::open(self.tmp.path().join(FILE)).unwrap()
    }

    /// For a test that issues more than its merchant may have open.
    fn raise_open_cap(&self) {
        let raised = "UPDATE merchant SET open_cap = 1000000, daily_count_cap = 1000000";
        self.raw().execute(raised, []).unwrap();
    }

    fn invoices(&self) -> i64 {
        let raw = self.raw();
        raw.query_row("SELECT count(*) FROM invoice", [], |row| row.get(0))
            .unwrap()
    }
}

/// Gives the bytes it was made with, again and again, and counts what it was asked for.
struct Fixed {
    bytes: Vec<u8>,
    asked: usize,
}

impl TryRng for Fixed {
    type Error = Infallible;

    fn try_next_u32(&mut self) -> Result<u32, Infallible> {
        panic!("a nonce is drawn as bytes")
    }

    fn try_next_u64(&mut self) -> Result<u64, Infallible> {
        panic!("a nonce is drawn as bytes")
    }

    fn try_fill_bytes(&mut self, dst: &mut [u8]) -> Result<(), Infallible> {
        self.asked += dst.len();
        for (to, from) in dst.iter_mut().zip(self.bytes.iter().cycle()) {
            *to = *from;
        }
        Ok(())
    }
}

impl TryCryptoRng for Fixed {}

#[derive(Debug)]
struct NoEntropy;

impl std::fmt::Display for NoEntropy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "no entropy")
    }
}

impl std::error::Error for NoEntropy {}

/// A generator of the operating system that cannot answer.
struct Broken;

impl TryRng for Broken {
    type Error = NoEntropy;

    fn try_next_u32(&mut self) -> Result<u32, NoEntropy> {
        Err(NoEntropy)
    }

    fn try_next_u64(&mut self) -> Result<u64, NoEntropy> {
        Err(NoEntropy)
    }

    fn try_fill_bytes(&mut self, _: &mut [u8]) -> Result<(), NoEntropy> {
        Err(NoEntropy)
    }
}

impl TryCryptoRng for Broken {}

#[test]
fn nonces_have_128_random_bits_and_a_unique_index() {
    let mut shop = shop();
    shop.raise_open_cap();

    // The nonce is the generator's 16 bytes and nothing else: no counter, no clock, no fixed part.
    let bytes: Vec<u8> = (0..16).map(|i| 0xf0 + i).collect();
    let mut fixed = Fixed {
        bytes: bytes.clone(),
        asked: 0,
    };
    let first = shop.issue_with(&TESTNET, &mut fixed, 1_000).unwrap();
    assert_eq!(fixed.asked, 16);
    assert_eq!(URL_SAFE_NO_PAD.decode(&first.nonce).unwrap(), bytes);
    assert_eq!(first.nonce.len(), 22);

    // A generator that repeats is refused by the index, with no second draw and no second row.
    let again = shop.issue_with(&TESTNET, &mut fixed, 2_000);
    assert!(matches!(again, Err(InvoiceError::NonceRepeated)));
    assert_eq!(fixed.asked, 32);
    assert_eq!(shop.invoices(), 1);
    let kept = invoice::by_nonce(&shop.db, &first.nonce).unwrap().unwrap();
    assert_eq!(kept.amount_zat, 1_000);

    // The index is the database's own: it refuses the row whoever writes it.
    let raw = shop.raw();
    let copy = "INSERT INTO invoice (nonce, merchant_id, request_digest, amount_zat, network, rate, \
        payout_amount, payee, deployment, nonce_hash, invoice_key, issued_height, deadline, \
        lifetime, issued_at_ms, closes_at_ms, state) \
        SELECT nonce, merchant_id, request_digest, amount_zat, network, rate, payout_amount, payee, \
        deployment, randomblob(32), randomblob(32), issued_height, deadline, lifetime, \
        issued_at_ms, closes_at_ms, state FROM invoice";
    let refused = raw.execute(copy, []).unwrap_err();
    assert!(refused.to_string().contains("invoice.nonce"), "{refused}");
    drop(raw);

    // A generator that fails gives no invoice: nothing weaker stands in for it.
    let failed = shop.issue_with(&TESTNET, &mut Broken, 1_000);
    assert!(matches!(failed, Err(InvoiceError::Generator)));
    assert_eq!(shop.invoices(), 1);

    // From the generator of the operating system: 22 characters of the URL alphabet for 16 bytes,
    // none of them twice.
    let mut seen = BTreeSet::from([first.nonce]);
    for _ in 0..200 {
        let nonce = shop.issue(1_000).nonce;
        assert_eq!(URL_SAFE_NO_PAD.decode(&nonce).unwrap().len(), 16);
        let alphabet = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        assert!(nonce.bytes().all(alphabet), "{nonce}");
        assert!(seen.insert(nonce));
    }
    assert_eq!(shop.invoices(), 201);
}

#[test]
fn an_issued_invoice_is_recovered_from_its_nonce() {
    let mut shop = shop();
    let issued = shop.issue(12_345_678);
    let other = shop.issue(5_000);

    let found = invoice::by_nonce(&shop.db, &issued.nonce).unwrap().unwrap();
    assert_eq!(found, issued);
    assert_eq!(found.request_digest, [7; 32]);
    assert_eq!(found.amount_zat, 12_345_678);
    assert_eq!(found.address, world::address(1, 0));
    assert_eq!(found.network, TESTNET.zcash.caip2);
    assert_eq!(found.merchant, shop.merchant);
    assert_eq!(found.issued_height, AT.height);
    assert_eq!(found.heights, TESTNET.invoice_heights(AT.height));
    assert_eq!(found.issued_at_ms, AT.now_ms);
    assert_eq!(found.closes_at_ms, TESTNET.payment_closes_at_ms(AT.now_ms));
    assert_eq!(found.state, State::Created);

    // The nonce and nothing near it.
    assert_ne!(found, other);
    for near in [
        "",
        "missing",
        &issued.nonce[1..],
        &issued.nonce.to_lowercase(),
    ] {
        if near != issued.nonce {
            assert_eq!(invoice::by_nonce(&shop.db, near).unwrap(), None, "{near}");
        }
    }

    // After a restart too: the row is on disk, not in the process.
    let Shop { db, dir, tmp, .. } = shop;
    drop(db);
    drop(dir);
    let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
    let db = Db::open(&dir).unwrap();
    assert_eq!(invoice::by_nonce(&db, &issued.nonce).unwrap(), Some(issued));
}

#[test]
fn an_earlier_nonce_stays_valid_after_a_newer_invoice() {
    let mut shop = shop();
    // The same merchant, request and amount, three times.
    let first = shop.issue(1_000);
    let second = shop.issue(1_000);
    let third = shop.issue(1_000);
    assert_eq!(shop.invoices(), 3);
    for issued in [&first, &second, &third] {
        let found = invoice::by_nonce(&shop.db, &issued.nonce).unwrap().unwrap();
        assert_eq!(&found, issued);
        assert_eq!(found.state, State::Created);
        assert!(found.state.is_payable());
    }
    assert_ne!(first.nonce, second.nonce);
    assert_ne!(first.invoice_key, second.invoice_key);
}

#[test]
fn the_rate_is_fixed_and_stored_in_the_invoice() {
    let mut shop = shop();
    let before = shop.issue(12_345_678);
    assert_eq!(before.rate, TESTNET.rate);
    assert_eq!(before.payout_amount, "6172839000000000000");
    assert_eq!(
        before.payout_amount,
        TESTNET.payout_amount(12_345_678).unwrap()
    );

    // The rate changes: the next invoice has the new one, the issued one keeps its own.
    let mut changed = TESTNET;
    changed.rate = Rate::per_zec(3_000_000_000_000_000_000);
    let after = shop.issue_with(&changed, &mut SysRng, 12_345_678).unwrap();
    assert_eq!(after.rate, changed.rate);
    assert_eq!(after.payout_amount, "370370340000000000");
    let kept = invoice::by_nonce(&shop.db, &before.nonce).unwrap().unwrap();
    assert_eq!(kept, before);

    // What is stored is the text of the rate and of the amount, digit for digit.
    let raw = shop.raw();
    let stored: (String, String) = raw
        .query_row(
            "SELECT rate, payout_amount FROM invoice WHERE nonce = ?1",
            [&before.nonce],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(stored.0, "50000000000000000000");
    assert_eq!(stored.1, "6172839000000000000");

    // An amount with no payout gets no invoice.
    let count = shop.invoices();
    for (amount, rate) in [
        (0, TESTNET.rate),
        (21_000_000 * 100_000_000 + 1, TESTNET.rate),
        (1, Rate::per_zec(1)),
    ] {
        let mut params = TESTNET;
        params.rate = rate;
        let refused = shop.issue_with(&params, &mut SysRng, amount);
        assert!(matches!(refused, Err(InvoiceError::Amount(_))), "{amount}");
    }
    assert_eq!(shop.invoices(), count);
}

/// Every column an invoice is issued with refuses a change, by this service and by any connection
/// with the settings of one. Only the state moves, and the times it was served and refused at are
/// written once.
#[test]
fn the_terms_of_an_issued_invoice_cannot_be_changed() {
    let mut shop = shop();
    let issued = shop.issue(1_000);
    register(&shop.db, &new_merchant(2)).unwrap();
    let raw = shop.raw();
    let columns: Vec<String> = raw
        .prepare("SELECT name FROM pragma_table_info('invoice')")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(columns.len(), 20);
    let once = ["served_at_ms", "refused_at_ms"];
    for column in columns.iter().filter(|name| !once.contains(&name.as_str())) {
        // Another value of the kind the column holds, so that only the rule refuses it.
        let kind: String = raw
            .query_row(
                &format!("SELECT typeof({column}) FROM invoice"),
                [],
                |row| row.get(0),
            )
            .unwrap();
        let other = match (column.as_str(), kind.as_str()) {
            ("state", _) => "'EXPIRED'".to_owned(),
            ("nonce", _) => "'AAAAAAAAAAAAAAAAAAAAAA'".to_owned(),
            ("merchant_id", _) => "2".to_owned(),
            (_, "integer") => format!("{column} + 1"),
            (_, "text") => format!("{column} || '1'"),
            (_, "blob") => "zeroblob(32)".to_owned(),
            other => panic!("{other:?}"),
        };
        let changed = raw.execute(&format!("UPDATE invoice SET {column} = {other}"), []);
        if column == "state" {
            assert_eq!(changed, Ok(1));
        } else {
            let refused = changed.unwrap_err().to_string();
            assert!(refused.contains("never change"), "{column}: {refused}");
        }
    }
    let refused = raw.execute("DELETE FROM invoice", []).unwrap_err();
    assert!(refused.to_string().contains("never deleted"), "{refused}");
    drop(raw);
    let moved = Invoice {
        state: State::Expired,
        ..issued
    };
    assert_eq!(
        invoice::by_nonce(&shop.db, &moved.nonce).unwrap(),
        Some(moved)
    );
}

#[test]
fn an_invoice_row_holds_no_address_of_a_service() {
    let mut shop = shop();
    let issued = shop.issue(1_000);
    let raw = shop.raw();
    for table in ["invoice", "merchant"] {
        let mut statement = raw.prepare(&format!("SELECT * FROM {table}")).unwrap();
        let names: Vec<String> = statement
            .column_names()
            .iter()
            .map(|n| n.to_string())
            .collect();
        let mut rows = statement.query([]).unwrap();
        let row = rows.next().unwrap().unwrap();
        for (at, name) in names.iter().enumerate() {
            assert!(
                !name.contains("url") && !name.contains("callback"),
                "{name}"
            );
            if let rusqlite::types::ValueRef::Text(text) = row.get_ref(at).unwrap() {
                let text = std::str::from_utf8(text).unwrap();
                assert!(
                    !text.contains("://") && !text.contains("http"),
                    "{name}: {text}"
                );
            }
        }
    }
    // And what the deployment text is: the chain and the contract, not where to reach them.
    assert_eq!(issued.deployment, shop.chain.deployment());
}

#[test]
fn the_payout_of_an_invoice_comes_from_its_row() {
    let mut shop = shop();
    let issued = shop.issue(50_000_000);
    let asked = Payout {
        deployment: shop.chain.deployment().to_owned(),
        nonce_hash: shop.chain.nonce_hash(&issued.nonce),
        payee: PAYEE.parse().unwrap(),
        amount: "25000000000000000000".parse().unwrap(),
    };
    assert_eq!(issued.payout::<FakeSettlement>().unwrap(), asked);
    assert_eq!(issued.nonce_hash, asked.nonce_hash);
    assert_eq!(
        issued.invoice_key,
        shop.chain.invoice_key(&asked.nonce_hash)
    );
    assert_eq!(issued.payee, asked.payee.to_string());

    // A later deployment: its invoices carry its name, and the earlier invoice keeps the one it was
    // issued under, so a payout of it cannot be sent to the new contract by reading the row.
    let earlier = shop.chain.deployment().to_owned();
    shop.chain = chain(LATER_CONTRACT);
    assert_ne!(shop.chain.deployment(), earlier);
    let later = shop.issue(50_000_000);
    assert_eq!(later.deployment, shop.chain.deployment());
    let kept = invoice::by_nonce(&shop.db, &issued.nonce).unwrap().unwrap();
    assert_eq!(kept.deployment, earlier);
    assert_eq!(kept.payout::<FakeSettlement>().unwrap(), asked);
}

#[test]
fn an_invoice_needs_a_merchant() {
    let mut shop = shop();
    shop.merchant = MerchantId::from_row_id(99);
    let new = shop.asks(1_000);
    let refused = invoice::issue(&mut shop.db, &TESTNET, &shop.chain, &mut SysRng, AT, &new);
    assert!(matches!(refused, Err(InvoiceError::NoMerchant)));
    assert_eq!(shop.invoices(), 0);
}

#[test]
fn a_merchant_is_registered_once_and_read_back() {
    let shop = shop();
    let stored = merchant::by_id(&shop.db, shop.merchant).unwrap().unwrap();
    let asked = new_merchant(1);
    assert_eq!(stored.key_id, asked.key_id);
    assert_eq!(
        (stored.account, stored.diversifier_index),
        (1, world::FIRST)
    );
    assert_eq!(stored.address, world::address(1, 0));
    assert_eq!(stored.receiver, world::receiver(1, 0));
    assert_eq!(stored.payee, PAYEE);
    assert_eq!(stored.open_cap, 10);
    assert_eq!(stored.daily_count_cap, 100);
    assert_eq!(stored.daily_value_cap_zat, 50_000_000);
    assert_eq!(stored.created_at_ms, AT.now_ms);
    assert_eq!(
        merchant::by_id(&shop.db, MerchantId::from_row_id(99)).unwrap(),
        None
    );

    // Two merchants never share a key id or a position in the wallet, which is an address.
    let second = new_merchant(2);
    type Change = fn(&mut NewMerchant);
    let shared: [Change; 2] = [
        |m| m.key_id = "shop-1".to_owned(),
        |m| {
            m.account = 1;
            m.diversifier_index = world::FIRST;
        },
    ];
    for share in shared {
        let mut taken = second.clone();
        share(&mut taken);
        assert!(matches!(
            register(&shop.db, &taken),
            Err(MerchantError::Taken)
        ));
    }
    // The same account at another index is another address.
    let mut sibling = second.clone();
    sibling.account = 1;
    sibling.diversifier_index = world::FIRST + 9;
    assert!(register(&shop.db, &sibling).is_ok());

    // The longest key id.
    let mut third = new_merchant(3);
    third.key_id = "k".repeat(64);
    let third = register(&shop.db, &third).unwrap();
    let stored = merchant::by_id(&shop.db, third).unwrap().unwrap();
    assert_eq!(stored.key_id.len(), 64);
}

#[test]
fn a_merchant_with_a_wrong_field_is_refused() {
    let shop = shop();
    type Change = fn(&mut NewMerchant);
    let key_ids: [Change; 8] = [
        |m| m.key_id = String::new(),
        |m| m.key_id = "a".repeat(65),
        |m| m.key_id = "-shop".to_owned(),
        |m| m.key_id = "-".to_owned(),
        |m| m.key_id = "../shop".to_owned(),
        |m| m.key_id = "Shop".to_owned(),
        |m| m.key_id = "shop.key".to_owned(),
        |m| m.key_id = "0a".repeat(32),
    ];
    for change in key_ids {
        let mut wrong = new_merchant(2);
        change(&mut wrong);
        assert!(matches!(
            register(&shop.db, &wrong),
            Err(MerchantError::KeyId)
        ));
    }
    // The check address of an account is no shop's.
    let mut wrong = new_merchant(2);
    wrong.diversifier_index = 0;
    let refused = register(&shop.db, &wrong);
    assert!(matches!(refused, Err(MerchantError::CheckAddress)));
    // An account that no import has.
    let mut wrong = new_merchant(2);
    wrong.account = 2;
    let refused = register(&shop.db, &wrong);
    assert!(matches!(refused, Err(MerchantError::Account)));
    // A wallet without the account, and one of another network than the service.
    let (new, now_ms) = (new_merchant(2), AT.now_ms);
    let empty = Said::default();
    let refused = merchant::register::<FakeSettlement>(&shop.db, &TESTNET, &empty, &new, now_ms);
    assert!(matches!(refused, Err(MerchantError::NoAccount)));
    let mut other = TESTNET;
    other.zcash.unified_address_prefix = "u1";
    let refused =
        merchant::register::<FakeSettlement>(&shop.db, &other, &EveryAccount, &new, now_ms);
    assert!(matches!(refused, Err(MerchantError::Address)));
    for payee in ["", "0x1234", "alice", "utest1shop2"] {
        let mut wrong = new_merchant(2);
        wrong.payee = payee.to_owned();
        assert!(
            matches!(register(&shop.db, &wrong), Err(MerchantError::Payee(_))),
            "{payee}"
        );
    }
    // With one letter of the wrong size.
    let mut wrong = new_merchant(2);
    wrong.payee = PAYEE.replace('E', "e");
    let refused = register(&shop.db, &wrong).unwrap_err();
    assert!(matches!(refused, MerchantError::Payee(_)));
    assert!(!refused.to_string().contains(&wrong.payee), "{refused}");
    // An address of the payout chain in another spelling.
    for payee in [
        PAYEE.to_lowercase(),
        PAYEE.to_uppercase().replace("0X", "0x"),
        PAYEE[2..].to_owned(),
    ] {
        let mut wrong = new_merchant(2);
        wrong.payee.clone_from(&payee);
        let refused = register(&shop.db, &wrong).unwrap_err();
        assert!(matches!(refused, MerchantError::PayeeForm), "{payee}");
        assert!(!refused.to_string().contains(PAYEE), "{refused}");
    }
    let zero: [Change; 3] = [
        |m| m.open_cap = 0,
        |m| m.daily_count_cap = 0,
        |m| m.daily_value_cap_zat = 0,
    ];
    for change in zero {
        let mut wrong = new_merchant(2);
        change(&mut wrong);
        assert!(matches!(
            register(&shop.db, &wrong),
            Err(MerchantError::ZeroCap)
        ));
    }
    // Nothing of the above left a row.
    let merchants: i64 = shop
        .raw()
        .query_row("SELECT count(*) FROM merchant", [], |row| row.get(0))
        .unwrap();
    assert_eq!(merchants, 1);
}

/// The most a merchant is paid for per day is checked against what the payout contract pays per day
/// when the merchant is written, not when a payout fails.
#[test]
fn a_daily_value_cap_must_fit_the_day_of_the_payout_contract() {
    let shop = shop();
    // 0.5 ZEC is 25 tokens at the testnet rate: a quarter of the contract's 100.
    let mut at_the_limit = new_merchant(2);
    at_the_limit.daily_value_cap_zat = 50_000_000;
    assert!(register(&shop.db, &at_the_limit).is_ok());
    for cap in [50_000_001, 100_000_000, 200_000_000, u64::MAX] {
        let mut over = new_merchant(3);
        over.daily_value_cap_zat = cap;
        let refused = register(&shop.db, &over);
        assert!(
            matches!(refused, Err(MerchantError::DailyValueCap)),
            "{cap}"
        );
    }
    // With a contract that pays less, the same number no longer fits.
    let mut smaller = TESTNET;
    smaller.settlement.daily_cap /= 2;
    let mut same = new_merchant(3);
    same.daily_value_cap_zat = 50_000_000;
    let refused =
        merchant::register::<FakeSettlement>(&shop.db, &smaller, &EveryAccount, &same, AT.now_ms);
    assert!(matches!(refused, Err(MerchantError::DailyValueCap)));
}

#[test]
fn the_address_of_a_merchant_never_changes_and_the_merchant_stays() {
    let shop = shop();
    let raw = shop.raw();
    let changes = [
        "id = id + 1",
        "account = account + 1",
        "diversifier_index = diversifier_index + 1",
        "address = address || 'x'",
        "receiver = zeroblob(43)",
    ];
    for column in changes {
        let refused = raw
            .execute(&format!("UPDATE merchant SET {column}"), [])
            .unwrap_err();
        assert!(
            refused.to_string().contains("never changes"),
            "{column}: {refused}"
        );
    }
    let refused = raw.execute("DELETE FROM merchant", []).unwrap_err();
    assert!(refused.to_string().contains("never deleted"), "{refused}");
    // The key id, the payee and the caps are the merchant's to change.
    let allowed = "UPDATE merchant SET key_id = 'shop-9', payee = 'p', open_cap = 11, \
        daily_count_cap = 12, daily_value_cap_zat = 13";
    assert_eq!(raw.execute(allowed, []), Ok(1));
    drop(raw);
    let kept = merchant::by_id(&shop.db, shop.merchant).unwrap().unwrap();
    assert_eq!(kept.address, world::address(1, 0));
    assert_eq!((kept.key_id.as_str(), kept.open_cap), ("shop-9", 11));
}

/// No single invoice is larger than what its merchant is paid for in a day.
#[test]
fn an_invoice_above_the_daily_value_cap_of_its_merchant_is_refused() {
    let mut shop = shop();
    assert_eq!(shop.issue(50_000_000).amount_zat, 50_000_000);
    for amount in [50_000_001, 100_000_000, 2_100_000_000_000_000] {
        let refused = shop.issue_with(&TESTNET, &mut SysRng, amount);
        assert!(
            matches!(refused, Err(InvoiceError::AboveDailyValueCap)),
            "{amount}"
        );
    }
    assert_eq!(shop.invoices(), 1);

    // The cap is the one of the row at the time of issue.
    shop.raw()
        .execute("UPDATE merchant SET daily_value_cap_zat = 999", [])
        .unwrap();
    assert!(shop.issue_with(&TESTNET, &mut SysRng, 1_000).is_err());
    assert_eq!(shop.issue(999).amount_zat, 999);
}

/// Rule F8: what finds the payout of an invoice is not in its debug text, nor in that of the payout.
#[test]
fn the_debug_text_of_an_invoice_and_its_payout_holds_no_nonce_hash_or_key() {
    let mut shop = shop();
    let issued = shop.issue(1_000);
    let payout = issued.payout::<FakeSettlement>().unwrap();
    let hex = |bytes: &[u8]| bytes.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let list = |bytes: &[u8]| format!("{bytes:?}");
    for text in [
        format!("{issued:?}"),
        format!("{payout:?}"),
        format!("{issued:#?}"),
    ] {
        let lower = text.to_lowercase();
        assert!(!text.contains(&issued.nonce), "{text}");
        for secret in [
            &issued.nonce_hash,
            &issued.invoice_key,
            &issued.request_digest,
        ] {
            assert!(!lower.contains(&hex(secret)), "{text}");
            assert!(!text.contains(&list(secret)), "{text}");
            assert!(!text.contains(&list(secret)[1..40]), "{text}");
        }
        assert!(text.contains(".."), "{text}");
    }
    assert!(format!("{issued:?}").contains("1000"));
    assert!(format!("{payout:?}").contains(&payout.amount.to_string()));
}

/// A time that the database cannot hold is refused as that, and writes nothing.
#[test]
fn a_time_past_the_range_of_the_database_is_refused() {
    let mut shop = shop();
    for now_ms in [u64::MAX, i64::MAX as u64 + 1, i64::MAX as u64] {
        let at = IssuedAt { now_ms, ..AT };
        let new = shop.asks(1_000);
        let refused = invoice::issue(&mut shop.db, &TESTNET, &shop.chain, &mut SysRng, at, &new);
        assert!(matches!(refused, Err(InvoiceError::Time)), "{now_ms}");
    }
    assert_eq!(shop.invoices(), 0);
    let refused = merchant::register::<FakeSettlement>(
        &shop.db,
        &TESTNET,
        &EveryAccount,
        &new_merchant(2),
        i64::MAX as u64 + 1,
    );
    assert!(matches!(refused, Err(MerchantError::Time)));
}

/// What a row holds is what is read: a state or a rate that is none makes the invoice unreadable, it
/// is not read as something else.
#[test]
fn a_row_that_was_damaged_is_not_read_as_an_invoice() {
    for (damage, what) in [
        ("UPDATE invoice SET state = 'PAID_TWICE'", "state"),
        ("UPDATE invoice SET rate = 'fifty'", "rate"),
    ] {
        let mut shop = shop();
        let issued = shop.issue(1_000);
        let raw = shop.raw();
        raw.execute_batch(
            "DROP TRIGGER invoice_terms_are_fixed; DROP TRIGGER invoice_state_moves_forward",
        )
        .unwrap();
        assert_eq!(raw.execute(damage, []), Ok(1), "{damage}");
        drop(raw);
        let read = invoice::by_nonce(&shop.db, &issued.nonce);
        assert!(
            matches!(read, Err(DbError::Corrupt(found)) if found == what),
            "{damage}: {read:?}"
        );
    }
}

/// The rules the schema itself keeps, for a connection with the settings of the service. (One that
/// leaves recursive triggers off can still replace a row: the schema cannot refuse that.)
/// The states and their moves are tested in `db.rs`, against `pay_core::invoice::State`.
#[test]
fn the_schema_refuses_rows_that_break_its_rules() {
    let mut shop = shop();
    let issued = shop.issue(1_000);
    let raw = shop.raw();
    raw.execute_batch("PRAGMA foreign_keys = ON").unwrap();
    let copy = |change: &str| {
        // The issued row again, as a new row, with one column changed.
        let columns = [
            "nonce",
            "merchant_id",
            "request_digest",
            "amount_zat",
            "network",
            "rate",
            "payout_amount",
            "payee",
            "deployment",
            "nonce_hash",
            "invoice_key",
            "issued_height",
            "deadline",
            "lifetime",
            "issued_at_ms",
            "closes_at_ms",
            "state",
        ];
        let (column, value) = change.split_once(" = ").unwrap();
        let fresh = |name: &str| match name {
            "nonce" => "'BBBBBBBBBBBBBBBBBBBBBB'".to_owned(),
            "nonce_hash" | "invoice_key" => "randomblob(32)".to_owned(),
            other => other.to_owned(),
        };
        let values: Vec<String> = columns
            .iter()
            .map(|name| {
                if *name == column {
                    value.to_owned()
                } else {
                    fresh(name)
                }
            })
            .collect();
        raw.execute(
            &format!(
                "INSERT INTO invoice ({}) SELECT {} FROM invoice WHERE id = 1",
                columns.join(", "),
                values.join(", ")
            ),
            [],
        )
    };
    let refused = [
        ("merchant_id = 99", "FOREIGN KEY"),
        ("nonce = nonce", "UNIQUE"),
        ("nonce_hash = nonce_hash", "UNIQUE"),
        ("invoice_key = invoice_key", "UNIQUE"),
        ("nonce = 'short'", "CHECK"),
        ("request_digest = zeroblob(31)", "CHECK"),
        ("nonce_hash = zeroblob(33)", "CHECK"),
        ("invoice_key = zeroblob(31)", "CHECK"),
        ("amount_zat = 0", "CHECK"),
        ("amount_zat = -1", "CHECK"),
        ("amount_zat = 'ten'", "cannot store"),
        ("nonce = 5", "CHECK"),
        ("payout_amount = NULL", "NOT NULL"),
        ("state = 'SEEN'", "starts as CREATED"),
    ];
    for (change, why) in refused {
        let Err(error) = copy(change) else {
            panic!("{change} was taken");
        };
        let error = error.to_string();
        assert!(error.contains(why), "{change}: {error}");
    }
    assert_eq!(shop.invoices(), 1);
    // The same statement with nothing wrong is taken, so each refusal above was for its one change.
    assert_eq!(copy("amount_zat = 2"), Ok(1));
    assert_eq!(
        invoice::by_nonce(&shop.db, &issued.nonce).unwrap(),
        Some(issued)
    );
}

#[test]
fn every_connection_has_the_required_settings() {
    let shop = shop();
    let required = Settings::required();
    assert_eq!(required.journal_mode, "wal");
    assert_eq!(required.synchronous, 2);
    assert!(required.foreign_keys);
    assert!(!required.trusted_schema);
    assert!(required.recursive_triggers);
    assert_eq!(required.busy_timeout_ms, 5_000);
    assert_eq!(shop.db.settings().unwrap(), required);
    let second = Db::open(&shop.dir).unwrap();
    assert_eq!(second.settings().unwrap(), required);
    assert_eq!(
        second.schema_version().unwrap(),
        shop.db.schema_version().unwrap()
    );

    for name in [FILE.to_owned(), format!("{FILE}-wal")] {
        assert!(shop.tmp.path().join(name).is_file());
    }
}

#[test]
fn a_backup_taken_while_the_service_writes_opens_whole() {
    let mut shop = shop();
    shop.raise_open_cap();
    let kept = shop.issue(1_000);
    let stop = Arc::new(AtomicBool::new(false));
    let (began, has_begun) = std::sync::mpsc::channel();
    let written = Arc::new(AtomicI64::new(0));
    let writer = {
        let (dir, stop) = (Arc::clone(&shop.dir), Arc::clone(&stop));
        let count = Arc::clone(&written);
        let (chain, merchant) = (chain(CONTRACT), shop.merchant);
        std::thread::spawn(move || {
            let mut db = Db::open(&dir).unwrap();
            let new = NewInvoice {
                merchant,
                request_digest: [9; 32],
                amount_zat: 1_000,
            };
            let mut written = 0;
            while !stop.load(Ordering::Relaxed) || written < 20 {
                invoice::issue(&mut db, &TESTNET, &chain, &mut SysRng, AT, &new).unwrap();
                written += 1;
                count.store(written, Ordering::Relaxed);
                if written == 1 {
                    began.send(()).unwrap();
                }
            }
            written
        })
    };

    // Every copy is taken while the other connection writes.
    has_begun.recv().unwrap();
    let mut copies = Vec::new();
    for _ in 0..5 {
        let (tmp, to) = data_dir();
        shop.db.backup_to(&to).unwrap();
        // The copy has the name of a database and nothing beside it.
        let names: Vec<_> = std::fs::read_dir(tmp.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(names, [FILE]);
        // A second backup never writes over the first.
        assert!(matches!(
            shop.db.backup_to(&to),
            Err(DbError::BackupExists(_))
        ));
        copies.push((tmp, to));
        // The next copy is taken after more was written.
        let seen = written.load(Ordering::Relaxed);
        while written.load(Ordering::Relaxed) < seen + 2 && !writer.is_finished() {
            std::thread::yield_now();
        }
    }
    stop.store(true, Ordering::Relaxed);
    let written: i64 = writer.join().unwrap();

    let mut counts = Vec::new();
    for (tmp, to) in &copies {
        let raw = Connection::open(tmp.path().join(FILE)).unwrap();
        let check: String = raw
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))
            .unwrap();
        assert_eq!(check, "ok");
        drop(raw);
        // It opens as the service's own database, with the invoice that was there before.
        let copy = Db::open(to).unwrap();
        assert_eq!(
            copy.schema_version().unwrap(),
            shop.db.schema_version().unwrap()
        );
        assert_eq!(
            invoice::by_nonce(&copy, &kept.nonce).unwrap().as_ref(),
            Some(&kept)
        );
        let raw = Connection::open(tmp.path().join(FILE)).unwrap();
        let count: i64 = raw
            .query_row("SELECT count(*) FROM invoice", [], |row| row.get(0))
            .unwrap();
        assert!((2..=written + 1).contains(&count), "{count} of {written}");
        counts.push(count);
    }
    assert_eq!(shop.invoices(), written + 1);
    assert!(counts.is_sorted(), "{counts:?}");
    assert!(counts[0] < counts[4], "{counts:?}");
}

/// Connections that issue at the same time wait for each other: none is refused for being second.
#[test]
fn invoices_issued_at_once_from_many_connections_are_all_stored() {
    let shop = shop();
    shop.raise_open_cap();
    let issuing: Vec<_> = (0..8)
        .map(|_| {
            let (dir, merchant) = (Arc::clone(&shop.dir), shop.merchant);
            std::thread::spawn(move || {
                let mut db = Db::open(&dir).unwrap();
                let chain = chain(CONTRACT);
                let new = NewInvoice {
                    merchant,
                    request_digest: [3; 32],
                    amount_zat: 1_000,
                };
                (0..20)
                    .map(|_| invoice::issue(&mut db, &TESTNET, &chain, &mut SysRng, AT, &new))
                    .filter(Result::is_err)
                    .count()
            })
        })
        .collect();
    let refused: usize = issuing.into_iter().map(|one| one.join().unwrap()).sum();
    assert_eq!(refused, 0);
    assert_eq!(shop.invoices(), 160);
}

/// An invoice is read from its own row: what the merchant row or the parameters say later does not
/// change it.
#[test]
fn an_issued_invoice_keeps_what_it_was_issued_with() {
    let mut shop = shop();
    let mut then = TESTNET;
    then.zcash.caip2 = "zcash:then";
    then.invoice.max_timeout_secs = 600;
    then.invoice.margin_blocks = 7;
    let at = IssuedAt {
        height: 2_000_000,
        now_ms: 1_700_000_000_000,
    };
    let new = shop.asks(1_000);
    let issued = invoice::issue(&mut shop.db, &then, &shop.chain, &mut SysRng, at, &new).unwrap();
    assert_eq!(issued.network, "zcash:then");
    assert_eq!(issued.issued_height, 2_000_000);
    assert_eq!(issued.heights, then.invoice_heights(2_000_000));
    assert_ne!(issued.heights, TESTNET.invoice_heights(2_000_000));
    assert!(issued.heights.deadline < issued.heights.lifetime);
    assert_eq!(issued.issued_at_ms, 1_700_000_000_000);
    assert_eq!(
        issued.closes_at_ms,
        then.payment_closes_at_ms(1_700_000_000_000)
    );
    assert_ne!(issued.issued_at_ms, issued.closes_at_ms);

    // Each value is in the column of its name.
    let row = (
        issued.network.clone(),
        issued.payee.clone(),
        issued.issued_height,
        issued.heights.deadline,
        issued.heights.lifetime,
        issued.issued_at_ms,
        issued.closes_at_ms,
    );
    let stored = shop
        .raw()
        .query_row(
            "SELECT network, payee, issued_height, deadline, lifetime, issued_at_ms, closes_at_ms \
             FROM invoice WHERE nonce = ?1",
            [&issued.nonce],
            |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            },
        )
        .unwrap();
    assert_eq!(row, stored);

    // The shop is paid elsewhere from now on; the invoice is paid where it said.
    shop.raw()
        .execute(
            "UPDATE merchant SET payee = ?1",
            ["0x00000000000000000000000000000000000000B0"],
        )
        .unwrap();
    let found = invoice::by_nonce(&shop.db, &issued.nonce).unwrap().unwrap();
    assert_eq!(found, issued);
    assert_eq!(found.payee, PAYEE);
    assert_eq!(
        found.payout::<FakeSettlement>().unwrap().payee,
        PAYEE.parse().unwrap()
    );
}

/// The cap of a merchant was measured at the rate of the day it was registered. An invoice is
/// measured again at the rate it is issued with.
#[test]
fn an_invoice_above_the_day_of_the_contract_at_the_rate_of_issue_is_refused() {
    let mut shop = shop();
    let mut dearer = TESTNET;
    dearer.rate = Rate::per_zec(500_000_000_000_000_000_000);
    for amount in [50_000_000, 12_345_678, 5_000_001] {
        let refused = shop.issue_with(&dearer, &mut SysRng, amount);
        assert!(
            matches!(refused, Err(InvoiceError::AboveContractDay)),
            "{amount}: {refused:?}"
        );
    }
    assert_eq!(shop.invoices(), 0);
    // A quarter of the contract's day, 25 tokens, is 5,000,000 zatoshi at this rate.
    let issued = shop.issue_with(&dearer, &mut SysRng, 5_000_000).unwrap();
    assert_eq!(issued.payout_amount, "25000000000000000000");
}

/// Rule F8: the digest of the request is not in the debug text of what was asked.
#[test]
fn the_debug_text_of_a_request_for_an_invoice_holds_no_digest() {
    let asked = NewInvoice {
        merchant: MerchantId::from_row_id(1),
        request_digest: [0xab; 32],
        amount_zat: 1_000,
    };
    let text = format!("{asked:?}").to_lowercase();
    assert!(text.contains("1000"), "{text}");
    for digest in ["171", "ab, ab", "abab", "0xab"] {
        assert!(!text.contains(digest), "{text}");
    }
}

/// Moves an invoice through `states`, as the watcher does over time.
fn move_to(shop: &Shop, invoice: &Invoice, states: &[State]) {
    let sql = "UPDATE invoice SET state = ?1 WHERE nonce = ?2";
    for state in states {
        let moved = shop.raw().execute(sql, (state.name(), &invoice.nonce));
        assert_eq!(moved, Ok(1), "{}", state.name());
    }
}

#[test]
fn a_merchant_at_its_open_cap_gets_no_further_invoice() {
    let mut shop = shop();
    let other = register(&shop.db, &new_merchant(2)).unwrap();
    let cap = usize::try_from(new_merchant(1).open_cap).unwrap();
    let issued: Vec<_> = (0..cap).map(|_| shop.issue(1_000)).collect();
    let full = |shop: &mut Shop| {
        let before = shop.invoices();
        let refused = shop.issue_with(&TESTNET, &mut SysRng, 1_000);
        assert!(matches!(refused, Err(InvoiceError::OpenCap)), "{refused:?}");
        assert_eq!(shop.invoices(), before);
    };
    full(&mut shop);

    // The cap is each merchant's own.
    let elsewhere = NewInvoice {
        merchant: other,
        ..shop.asks(1_000)
    };
    let issue = |shop: &mut Shop, new: &NewInvoice| {
        invoice::issue(&mut shop.db, &TESTNET, &shop.chain, &mut SysRng, AT, new)
    };
    issue(&mut shop, &elsewhere).unwrap();
    full(&mut shop);

    // A paid invoice counts until it is confirmed, and gives its place then.
    move_to(&shop, &issued[0], &[State::Underpaid]);
    full(&mut shop);
    move_to(&shop, &issued[0], &[State::Seen]);
    full(&mut shop);
    move_to(&shop, &issued[0], &[State::Confirmed]);
    shop.issue(1_000);
    full(&mut shop);

    // One in review counts until every payment up to the end of its life was applied.
    move_to(&shop, &issued[1], &[State::UnderReview]);
    let lifetime = issued[1].heights.lifetime;
    let decided = "UPDATE scan SET scanned_height = ?1, decided_height = ?2";
    full(&mut shop);
    shop.raw()
        .execute(decided, (lifetime, lifetime - 1))
        .unwrap();
    full(&mut shop);
    shop.raw().execute(decided, (lifetime, lifetime)).unwrap();
    shop.issue(1_000);
    full(&mut shop);

    // The cap is read from the row at each issue.
    let raised = "UPDATE merchant SET open_cap = open_cap + 1 WHERE key_id = 'shop-1'";
    shop.raw().execute(raised, []).unwrap();
    shop.issue(1_000);
    full(&mut shop);
}

/// Whoever counts and whoever writes hold the same lock, so calls at once do not pass the cap.
#[test]
fn invoices_asked_for_at_once_do_not_pass_the_open_cap() {
    let shop = shop();
    let asking: Vec<_> = (0..8)
        .map(|_| {
            let (dir, new) = (Arc::clone(&shop.dir), shop.asks(1_000));
            std::thread::spawn(move || {
                let mut db = Db::open(&dir).unwrap();
                let chain = chain(CONTRACT);
                for _ in 0..5 {
                    match invoice::issue(&mut db, &TESTNET, &chain, &mut SysRng, AT, &new) {
                        Ok(_) | Err(InvoiceError::OpenCap) => {}
                        Err(other) => panic!("{other}"),
                    }
                }
            })
        })
        .collect();
    for one in asking {
        one.join().unwrap();
    }
    assert_eq!(shop.invoices(), i64::from(new_merchant(1).open_cap));
}
