//! Merchants with real addresses, a wallet that says what a test sets, and a source that answers as
//! a test sets. No network, and every key is made in the test.

#![allow(dead_code, clippy::unwrap_used)]

#[path = "../../../zcash-watch/tests/support/mod.rs"]
pub mod support;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ops::RangeInclusive;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use bsc_settle::fake::FakeSettlement;
use bsc_settle::ChainId;
use facilitator::db::{Db, Restored, FILE};
use facilitator::invoice::{self, Invoice, IssuedAt, NewInvoice};
use facilitator::merchant::{self, MerchantId, NewMerchant};
use facilitator::restore;
use facilitator::sync::QUESTION_LIMIT;
use facilitator::watch::{look, step, Birthdays, Outcome, Round, StepError};
use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::memo;
use pay_core::params::TESTNET;
use pay_core::settlement::Settlement;
use rand::rngs::SysRng;
use rusqlite::Connection;
use support::{
    block_hash, blocks, data_dir, key, transaction, Feed, Pool, TestTransaction, Transfer, HEIGHT,
};
use tokio::sync::Semaphore;
use tokio::time::Instant;
use zcash_client_backend::proto::compact_formats::{CompactBlock, CompactTx};
use zcash_client_backend::proto::service::TreeState;
use zcash_watch::{
    AccountKeys, BlockFeed, ChainSource, Detected, Found, Place, SourceError, ViewingKey,
    WalletError, WalletScan,
};

pub const AMOUNT: u64 = 1_000_000;
pub const NOW_MS: i64 = 1_800_000_000_000;

type Answer = Result<Option<Found>, SourceError>;

/// A server: the blocks of a [`Feed`], and one answer for each transaction.
pub struct Source {
    pub feed: Feed,
    /// Another server, once a test sets it.
    pub next: Mutex<Option<Arc<Feed>>>,
    /// The next answer about a transaction is the last one before [`Source::next`] is this.
    pub then: Mutex<Option<Arc<Feed>>>,
    /// How long an answer about a transaction or a block takes.
    pub delay: Mutex<Duration>,
    pub answers: Mutex<HashMap<[u8; 32], Answer>>,
    /// The transactions that were asked for.
    pub asked: Mutex<Vec<[u8; 32]>>,
    /// The kind of every question, also of those that are not about a transaction.
    questions: Mutex<Vec<&'static str>>,
    /// A transaction that is not answered while it is here.
    pub silent: Mutex<Option<[u8; 32]>>,
    /// More of them.
    pub mute: Mutex<HashSet<[u8; 32]>>,
    /// One that is answered only after this time.
    pub slow: Mutex<Option<([u8; 32], Duration)>>,
    /// A block that is in no answer.
    pub missing: Option<u32>,
    /// A transaction that no block holds, whatever the answer about it says.
    pub blockless: Mutex<Option<[u8; 32]>>,
    /// Each question for the tip takes one of these.
    pub open: Semaphore,
    /// Whether the next question for the tip ends in a panic.
    pub panics: Mutex<bool>,
}

impl Source {
    pub fn of(feed: Feed) -> Self {
        Self {
            feed,
            next: Mutex::default(),
            answers: Mutex::default(),
            asked: Mutex::default(),
            questions: Mutex::default(),
            silent: Mutex::default(),
            mute: Mutex::default(),
            then: Mutex::default(),
            delay: Mutex::default(),
            slow: Mutex::default(),
            missing: None,
            blockless: Mutex::default(),
            open: Semaphore::new(1_000_000),
            panics: Mutex::new(false),
        }
    }

    fn next(&self) -> Option<Arc<Feed>> {
        self.next.lock().unwrap().clone()
    }

    pub fn answer(&self, txid: [u8; 32], answer: Answer) {
        self.answers.lock().unwrap().insert(txid, answer);
    }

    pub fn place(&self, transaction: &TestTransaction, place: Place) {
        let bytes = transaction.bytes.clone();
        self.answer(transaction.txid, Ok(Some(Found { bytes, place })));
    }

    /// What was asked since the last call.
    pub fn take_asked(&self) -> Vec<[u8; 32]> {
        std::mem::take(&mut self.asked.lock().unwrap())
    }

    /// The kind of each question since the last call.
    pub fn take_questions(&self) -> Vec<&'static str> {
        std::mem::take(&mut self.questions.lock().unwrap())
    }

    async fn late(&self) {
        let delay = *self.delay.lock().unwrap();
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
    }

    /// Puts the transactions into the block that the answers about them name.
    fn fill(&self, block: &mut CompactBlock) {
        let blockless = *self.blockless.lock().unwrap();
        block
            .vtx
            .retain(|held| Some(&held.txid[..]) != blockless.as_ref().map(|id| &id[..]));
        for (txid, answer) in &*self.answers.lock().unwrap() {
            let Ok(Some(found)) = answer else { continue };
            let is_here = matches!(found.place, Place::Mined(at) if u64::from(at) == block.height);
            let is_held = block.vtx.iter().any(|held| held.txid == txid);
            if is_here && !is_held && blockless != Some(*txid) {
                block.vtx.push(CompactTx {
                    txid: txid.to_vec(),
                    ..CompactTx::default()
                });
            }
        }
    }

    fn question(&self, kind: &'static str) {
        self.questions.lock().unwrap().push(kind);
    }
}

impl ChainSource for Source {
    async fn tip(&self) -> Result<u32, SourceError> {
        self.question("tip");
        self.open.acquire().await.unwrap().forget();
        assert!(!std::mem::take(&mut *self.panics.lock().unwrap()));
        match self.next() {
            Some(feed) => feed.tip().await,
            None => self.feed.tip().await,
        }
    }

    async fn transaction(&self, txid: &[u8; 32]) -> Answer {
        self.question("transaction");
        self.asked.lock().unwrap().push(*txid);
        while *self.silent.lock().unwrap() == Some(*txid)
            || self.mute.lock().unwrap().contains(txid)
        {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        self.late().await;
        if let Some(then) = self.then.lock().unwrap().take() {
            *self.next.lock().unwrap() = Some(then);
        }
        let slow = *self.slow.lock().unwrap();
        if let Some((_, time)) = slow.filter(|(slow, _)| slow == txid) {
            tokio::time::sleep(time).await;
        }
        let answer = self.answers.lock().unwrap().get(txid).cloned();
        answer.unwrap_or(Ok(None))
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        self.question("mempool");
        Ok(Vec::new())
    }
}

impl BlockFeed for Source {
    async fn blocks(&self, heights: RangeInclusive<u32>) -> Result<Vec<CompactBlock>, SourceError> {
        self.question("blocks");
        self.late().await;
        if self.missing.is_some_and(|height| heights.contains(&height)) {
            return Err(SourceError::Unavailable);
        }
        let next = self.next();
        let feed = next.as_deref().unwrap_or(&self.feed);
        let mut given = feed.blocks(heights.clone()).await?;
        // The blocks before the first of the feed are there too, as they are in its hashes.
        let first = u32::try_from(feed.chain.0[0].height).unwrap();
        let before = *heights.start()..first.min(heights.end().saturating_add(1));
        given.splice(0..0, before.map(older_block));
        for block in &mut given {
            self.fill(block);
        }
        Ok(given)
    }

    async fn tree_state(&self, height: u32) -> Result<TreeState, SourceError> {
        self.question("tree state");
        match self.next() {
            Some(feed) => feed.tree_state(height).await,
            None => self.feed.tree_state(height).await,
        }
    }

    async fn hashes(
        &self,
        heights: RangeInclusive<u32>,
    ) -> Result<Vec<(u32, [u8; 32])>, SourceError> {
        self.question("hashes");
        self.late().await;
        match self.next() {
            Some(feed) => feed.hashes(heights).await,
            None => self.feed.hashes(heights).await,
        }
    }
}

fn older_block(height: u32) -> CompactBlock {
    CompactBlock {
        height: u64::from(height),
        hash: block_hash(0, height).to_vec(),
        ..CompactBlock::default()
    }
}

/// A wallet that says what the test sets.
#[derive(Default)]
pub struct Said {
    pub scanned: Option<u32>,
    pub listed: Vec<Detected>,
    /// The seed of the key and the birthday of each account.
    pub accounts: BTreeMap<u32, (u8, u32)>,
}

impl WalletScan for Said {
    fn fully_scanned(&self) -> Result<Option<u32>, WalletError> {
        Ok(self.scanned)
    }

    fn detected_since(&self, cursor: u32) -> Result<Vec<Detected>, WalletError> {
        let mut listed = self.listed.clone();
        listed.retain(|item| item.height > cursor);
        listed.sort_by_key(|item| (item.height, item.txid));
        Ok(listed)
    }
}

impl AccountKeys for Said {
    fn viewing_key(&self, account: u32) -> Result<Option<ViewingKey>, WalletError> {
        Ok(self.accounts.get(&account).map(|(seed, _)| key(*seed)))
    }
}

/// A wallet that has every account, each with the key of its [`seed`].
pub struct EveryAccount;

impl AccountKeys for EveryAccount {
    fn viewing_key(&self, account: u32) -> Result<Option<ViewingKey>, WalletError> {
        Ok(Some(key(seed(account))))
    }
}

/// The position of the first merchant of an account: the one before it is the check address. The
/// helpers count merchants from 0.
pub const FIRST: u32 = 1;

/// The address of the merchant at `position` of `account`.
pub fn address(account: u32, position: u32) -> String {
    key(seed(account)).address(FIRST + position).unwrap().text
}

impl Birthdays for Said {
    fn birthday(&self, account: u32) -> Result<Option<u32>, WalletError> {
        Ok(self.accounts.get(&account).map(|(_, birthday)| *birthday))
    }
}

/// The seed of the key of `account`, and the receiver of the merchant at `position` of it.
pub fn receiver(account: u32, position: u32) -> [u8; 43] {
    key(seed(account))
        .address(FIRST + position)
        .unwrap()
        .receiver
}

pub fn seed(account: u32) -> u8 {
    u8::try_from(account).unwrap() + 1
}

pub struct World {
    pub tmp: tempfile::TempDir,
    pub dir: Arc<DataDir>,
    pub db: Db,
    pub said: Said,
    pub source: Source,
    /// Two of the account 0, and one of the account 1.
    pub merchants: [MerchantId; 3],
    pub at_tip: bool,
    pub limit: Duration,
    /// How much of `limit` is for the transactions the wallet lists: all of it, when this is not set.
    pub listed: Option<Duration>,
    /// How long one answer may take.
    pub question: Duration,
}

/// Three merchants of two accounts that are scanned from [`HEIGHT`] on, with nothing found yet.
pub fn world() -> World {
    let (tmp, dir) = data_dir();
    let db = Db::open(&dir).unwrap();
    let register = |n: u8, account: u32, position: u32| {
        let new = NewMerchant {
            key_id: format!("shop-{n}"),
            account,
            diversifier_index: FIRST + position,
            payee: "0x00000000000000000000000000000000000A11cE".to_owned(),
            open_cap: 10,
            daily_count_cap: 100,
            daily_value_cap_zat: 50_000_000,
        };
        merchant::register::<FakeSettlement>(&db, &TESTNET, &EveryAccount, &new, 0).unwrap()
    };
    let merchants = [register(1, 0, 0), register(2, 0, 1), register(3, 1, 0)];
    let source = Source::of(Feed::of(&blocks(HEIGHT, &[&[]])));
    let accounts = BTreeMap::from([(0, (seed(0), HEIGHT)), (1, (seed(1), HEIGHT))]);
    World {
        tmp,
        dir,
        db,
        said: Said {
            scanned: Some(HEIGHT),
            listed: Vec::new(),
            accounts,
        },
        source,
        merchants,
        at_tip: true,
        limit: Duration::from_secs(60),
        listed: None,
        question: QUESTION_LIMIT,
    }
}

impl World {
    /// An invoice of merchant `index`, issued at `height`.
    pub fn issue(&mut self, index: usize, height: u32) -> Invoice {
        self.issue_at(index, height, 0)
    }

    pub fn issue_at(&mut self, index: usize, height: u32, now_ms: u64) -> Invoice {
        let id = ChainId::new(TESTNET.settlement.chain_id).unwrap();
        let contract = "0x5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e5e";
        let chain = FakeSettlement::new(id, contract.parse().unwrap(), 100);
        self.issue_on(&chain, index, IssuedAt { height, now_ms })
    }

    /// An invoice that is paid out by this adapter.
    pub fn issue_on<S: Settlement>(&mut self, chain: &S, index: usize, at: IssuedAt) -> Invoice {
        let new = NewInvoice {
            merchant: self.merchants[index],
            request_digest: [7; 32],
            amount_zat: AMOUNT,
        };
        invoice::issue(&mut self.db, &TESTNET, chain, &mut SysRng, at, &new).unwrap()
    }

    /// The wallet lists the transaction in the block `height`, and the source says the same.
    pub fn mine(&mut self, transaction: &TestTransaction, height: u32) {
        self.list(transaction, height);
        self.source.place(transaction, Place::Mined(height));
    }

    pub fn list(&mut self, transaction: &TestTransaction, height: u32) {
        let txid = transaction.txid;
        self.said.listed.retain(|item| item.txid != txid);
        self.said.listed.push(Detected { txid, height });
    }

    /// The wallet scanned up to `height`, which is the tip.
    pub fn scan(&mut self, height: u32) {
        self.said.scanned = Some(height);
        self.source.feed.tip = height;
    }

    fn round(&self) -> Round {
        let now = Instant::now();
        Round {
            now_ms: NOW_MS,
            at_tip: self.at_tip,
            listed_until: now + self.listed.unwrap_or(self.limit),
            until: now + self.limit,
            question: self.question,
        }
    }

    pub async fn step(&mut self) -> Result<Outcome, StepError> {
        let seen = look(&self.db, &self.said)?;
        let round = self.round();
        step(&mut self.db, &TESTNET, &self.source, &seen, round).await
    }

    /// A step that is dropped while it waits for the answer about `txid`, which never comes.
    pub async fn cut_step(&mut self, txid: [u8; 32]) {
        *self.source.silent.lock().unwrap() = Some(txid);
        self.source.take_asked();
        let seen = look(&self.db, &self.said).unwrap();
        let round = self.round();
        let source = &self.source;
        let asked = async {
            while !source.asked.lock().unwrap().contains(&txid) {
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        };
        tokio::select! {
            done = step(&mut self.db, &TESTNET, source, &seen, round) => panic!("{done:?}"),
            () = asked => {}
        }
        *source.silent.lock().unwrap() = None;
    }

    /// [`World::scan`] to `height` and one step.
    pub async fn step_at(&mut self, height: u32) -> Outcome {
        self.scan(height);
        self.step().await.unwrap()
    }

    /// The database is put back from the directory `backup`, when there is one, and the restore rule
    /// is run on it. Nothing else may hold the data directory.
    pub fn restored(&mut self, backup: Option<&Path>, now_ms: i64) -> Restored {
        let (_spare, spare) = data_dir();
        self.db = Db::open(&spare).unwrap();
        self.dir = spare;
        if let Some(backup) = backup {
            for beside in ["", "-wal", "-shm"] {
                let _ = std::fs::remove_file(self.tmp.path().join(format!("{FILE}{beside}")));
            }
            std::fs::copy(backup.join(FILE), self.tmp.path().join(FILE)).unwrap();
        }
        let restored = restore::run(self.tmp.path(), now_ms).unwrap();
        self.dir = Arc::new(DataDir::open(self.tmp.path()).unwrap());
        self.db = Db::open(&self.dir).unwrap();
        restored
    }

    pub fn state(&self, invoice: &Invoice) -> State {
        let stored = invoice::by_nonce(&self.db, &invoice.nonce).unwrap();
        stored.unwrap().state
    }

    /// The id of the row of the invoice.
    pub fn id(&self, invoice: &Invoice) -> i64 {
        let raw = Connection::open(self.tmp.path().join(FILE)).unwrap();
        let sql = "SELECT id FROM invoice WHERE nonce = ?1";
        let id = raw.query_row(sql, [&invoice.nonce], |row| row.get(0));
        id.unwrap()
    }

    pub fn change(&self, sql: &str) {
        let raw = Connection::open(self.tmp.path().join(FILE)).unwrap();
        raw.execute(sql, []).unwrap();
    }

    pub fn texts(&self, sql: &str) -> Vec<String> {
        let raw = Connection::open(self.tmp.path().join(FILE)).unwrap();
        let mut statement = raw.prepare(sql).unwrap();
        let rows = statement.query_map([], |row| row.get(0)).unwrap();
        rows.map(Result::unwrap).collect()
    }

    /// Reason, pool, position, amount and merchant of each report.
    pub fn reported(&self) -> Vec<String> {
        self.texts(
            "SELECT reason || ' ' || pool || ' ' || action || ' ' || ifnull(value_zat, '-') || ' ' \
            || ifnull(merchant_id, '-') FROM reported LEFT JOIN invoice i ON i.id = invoice_id \
            ORDER BY reported.id",
        )
    }

    /// Place and height of each stored payment.
    pub fn payments(&self) -> Vec<String> {
        self.texts(
            "SELECT place || ' ' || ifnull(mined_height, '-') || ' ' || value_zat \
            FROM payment ORDER BY id",
        )
    }

    /// The scanned height, the decided height and the tip, as they are stored.
    pub fn stored(&self) -> String {
        let sql = "SELECT ifnull(scanned_height, '-') || ' ' || ifnull(decided_height, '-') \
            || ' ' || ifnull(tip, '-') FROM scan";
        self.texts(sql).remove(0)
    }
}

/// An output with the memo of `invoice` to the merchant at `position` of `account`.
pub fn to(invoice: &Invoice, account: u32, position: u32, value_zat: u64) -> Transfer {
    let text = memo::for_nonce(&invoice.nonce).unwrap();
    transfer(&text, account, position, value_zat)
}

pub fn transfer(text: &str, account: u32, position: u32, value_zat: u64) -> Transfer {
    Transfer {
        owner: seed(account),
        sender: None,
        receiver: receiver(account, position),
        value_zat,
        memo: support::memo(text),
    }
}

/// A transaction that pays `value_zat` to an invoice of the first merchant.
pub fn pay(invoice: &Invoice, value_zat: u64) -> TestTransaction {
    transaction(Pool::Paid, &[to(invoice, 0, 0, value_zat)])
}
