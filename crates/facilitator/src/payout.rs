//! The payout worker: it pays the merchant of every `CONFIRMED` invoice through the settlement adapter
//! (`spec/v1.md` section 3).
//!
//! [`Worker::round`] goes over every invoice that a payout may follow and does one step for each, so one
//! that waits holds no other. No command starts the worker yet.
//!
//! Who decides what:
//!
//! - Whether a payment is deep and in time: [`ChainParams`]. Whether the payments confirm an invoice:
//!   [`invoice::apply`]. The worker only asks both again.
//! - Which state follows an answer of the contract: [`State::after_payout_answer`].
//! - Whether a transaction may go out: the settlement adapter. The worker never calls a payout dead and
//!   never pays in another way.
//!
//! An invoice is queued, that is moved to `SETTLING`, only when a second Zcash source shows the same deep
//! payments as the first one, and the first one shows them again after that. The transaction that moves
//! it compares both. Nothing new is signed on such an agreement once it is older than [`AGREED_FOR`].
//!
//! What a restart finds. An attempt is stored before it is handed to the adapter, and that it is handed
//! in is stored before that is done. The call that signs sends nothing. So a transaction that is not in
//! the database was never sent, and one that was handed in counts as one that may be included, however
//! the process ended. After a start every attempt without an end is handed in again before anything is
//! signed.
//!
//! Every line for the operator names the row of the invoice and never its nonce, a hash, a key or a
//! transaction (rule F8).

mod records;

pub(crate) use records::signed;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::Uri;
use pay_core::invoice::{Place, State};
use pay_core::params::ChainParams;
use pay_core::settlement::{
    Earlier, NotSent, PayoutOf, PayoutState, PayoutTxId, Reason, Sent, Settlement,
};
use tokio::sync::watch::Receiver;
use tokio::time::{timeout, Instant};
use zcash_watch::{AccountKeys, ChainSource, WalletError};

use crate::db::{Db, DbError};
use crate::invoice::{self, ApplyError, Deep, Invoice};
use crate::sync::QUESTION_LIMIT;
use crate::verify::ReadingNumber;
use crate::watch::{agrees, apply_known, covers, store_reports, Birthdays};
use records::{Open, Outcome, Queued, Stored};

/// The time between two rounds.
const PAUSE: Duration = Duration::from_secs(10);

/// How long after an answer that ends a payout the contract is asked once more. Only the same answer
/// ends it: a final state never changes again.
const FINAL_AFTER: Duration = Duration::from_secs(30);

/// How long both Zcash sources count as agreed. Before a signature after that they are asked again.
const AGREED_FOR: Duration = Duration::from_secs(10 * 60);

/// The wait after the first setback of a payout. It doubles with each one, up to [`MAX_WAIT`].
const FIRST_WAIT: Duration = Duration::from_secs(30);
const MAX_WAIT: Duration = Duration::from_secs(30 * 60);

/// How many transactions are signed for one invoice. After that a person has to look at it.
const MOST_ATTEMPTS: usize = 5;

/// An invoice that waits longer than this for one reason is an error in the log, once in this time.
const LONG_WAIT: Duration = Duration::from_secs(60 * 60);

/// A step asks the contract, stores what was signed and hands it in: one pass for each, and one for the
/// Zcash sources before them.
const PASSES: usize = 4;

/// The second Zcash source. Without one there is no worker, so without one nothing is paid.
#[derive(Debug)]
pub struct SecondSource<D>(D);

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum SecondSourceError {
    #[error("the second Zcash source is the same server as the first one: one server cannot confirm itself")]
    Same,
    #[error("the address of a Zcash source is not one of a server")]
    Address,
}

impl<D> SecondSource<D> {
    /// `client` asks the server at `url`, and `first` is the address of the source the watcher reads.
    /// Two names for one server pass, and so do two servers of one operator.
    pub fn new(first: &str, url: &str, client: D) -> Result<Self, SecondSourceError> {
        let (first, second) = (server(first), server(url));
        let first = first.ok_or(SecondSourceError::Address)?;
        let second = second.ok_or(SecondSourceError::Address)?;
        if first == second {
            return Err(SecondSourceError::Same);
        }
        Ok(Self(client))
    }

    pub fn client(&self) -> &D {
        &self.0
    }
}

/// The host and the port that an address leads to, in one spelling.
fn server(url: &str) -> Option<(String, u16)> {
    let uri: Uri = url.parse().ok()?;
    let port = match uri.scheme_str()? {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let host = uri.host()?;
    let bare = host.trim_start_matches('[').trim_end_matches(']');
    let host = match bare.parse::<IpAddr>() {
        Ok(ip) => ip.to_canonical().to_string(),
        Err(_) => bare.trim_end_matches('.').to_ascii_lowercase(),
    };
    (!host.is_empty()).then_some((host, uri.port_u16().unwrap_or(port)))
}

/// What the worker pays with and reads.
pub struct Config<S, C, D, W> {
    pub params: ChainParams,
    pub settlement: S,
    /// The Zcash source the watcher reads.
    pub chain: C,
    pub second: SecondSource<D>,
    pub wallet: W,
    /// In milliseconds since the Unix epoch.
    pub clock: Box<dyn Fn() -> u64 + Send + Sync>,
}

/// Why an invoice that is to be paid is not paid yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    OtherDeployment,
    NoContract,
    NoRecentScan,
    SecondSilent,
    SecondUnknown,
    SecondMempool,
    SecondHeight,
    SecondNotDeep,
    FirstChanged,
    AskedAgain,
    EarlierFirst,
    InFlight,
    NotInContract,
    Reverted,
    CannotLand,
    Refused,
    Adapter,
    NoAnswer,
    Record,
    TooMany,
}

impl Wait {
    /// The text a database stores and the operator reads.
    const fn name(self) -> &'static str {
        match self {
            Self::OtherDeployment => "it was issued for another contract",
            Self::NoContract => "the contract was asked and gave no answer",
            Self::NoRecentScan => "the watcher stored no chain tip a short time ago",
            Self::SecondSilent => "the second Zcash source gave no answer",
            Self::SecondUnknown => "the second Zcash source does not have the payment",
            Self::SecondMempool => "the second Zcash source has the payment in no block",
            Self::SecondHeight => "the second Zcash source has the payment in another block",
            Self::SecondNotDeep => "the payment is not deep enough at the second Zcash source",
            Self::FirstChanged => "the first Zcash source did not show the same payments again",
            Self::AskedAgain => "the contract holds a payment and is asked once more",
            Self::EarlierFirst => "the transactions of other invoices go first after a start",
            Self::InFlight => "its transaction waits for a block",
            Self::NotInContract => {
                "its transaction is in a block and the contract does not know it"
            }
            Self::Reverted => "its transaction was reverted",
            Self::CannotLand => "another transaction of the settler took the place of its own",
            Self::Refused => "the payout is refused",
            Self::Adapter => "something outside this payout is in the way",
            Self::NoAnswer => "the node gave no answer that can be used",
            Self::Record => "the stored transaction cannot be proven",
            Self::TooMany => "as many transactions were signed as may be",
        }
    }

    /// Whether only a person ends it. In `SETTLING` that is also a payment that a source does not show
    /// any more: no state leads back from there.
    const fn needs_a_person(self, state: State) -> bool {
        match self {
            Self::OtherDeployment | Self::Record | Self::TooMany => true,
            Self::SecondUnknown | Self::SecondHeight | Self::FirstChanged => {
                matches!(state, State::Settling)
            }
            _ => false,
        }
    }
}

/// Why both Zcash sources are asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Purpose {
    Queue,
    /// The invoice is queued, and nothing is signed on the old agreement.
    Renew,
}

/// What came of asking both Zcash sources.
enum Look {
    Agreed,
    /// The payments moved the invoice on: it is not to be paid now.
    Moved,
    Waits(Wait),
}

/// What this process learned. A new process learns it again.
#[derive(Default)]
struct Memory {
    /// The transactions that the adapter of this process was given.
    handed_in: HashSet<PayoutTxId>,
    /// Those of which it said that they cannot be included.
    ended: HashSet<PayoutTxId>,
    /// The first of two answers that end a payout, by the row of the invoice.
    answered: HashMap<i64, (PayoutState, Instant)>,
    /// When the operator was last told of a long wait.
    told: HashMap<i64, Instant>,
    /// Whether every invoice was looked at once.
    started: bool,
}

/// One failed step. The others go on.
#[derive(Debug, thiserror::Error)]
enum Failure {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("the payments of the invoice cannot be checked")]
    Payments,
    #[error("the wallet: {0}")]
    Wallet(#[from] WalletError),
    #[error("the clock gives a time the database cannot hold")]
    Clock,
}

impl From<ApplyError> for Failure {
    fn from(error: ApplyError) -> Self {
        match error {
            ApplyError::Db(error) => error.into(),
            ApplyError::Check(_) => Self::Payments,
            ApplyError::NoInvoice => DbError::Corrupt("invoice").into(),
        }
    }
}

/// Pays, with a connection to the database of its own. Only one may run on a database, and only one
/// with a settler key.
pub struct Worker<S, C, D, W> {
    config: Arc<Config<S, C, D, W>>,
    db: Db,
    memory: Memory,
}

/// An invoice and where it is stored.
struct Row {
    open: Open,
    invoice: Invoice,
}

impl<S, C, D, W> Worker<S, C, D, W>
where
    S: Settlement,
    C: ChainSource + Sync,
    D: ChainSource + Sync,
    W: AccountKeys + Birthdays + Sync,
{
    pub fn new(config: Arc<Config<S, C, D, W>>, db: Db) -> Self {
        let memory = Memory::default();
        Self { config, db, memory }
    }

    /// Rounds until `stop` holds true or nobody can set it any more. A step that began is not cut off, so
    /// this can go on for as long as the adapter and the sources take for one invoice.
    pub async fn run(mut self, mut stop: Receiver<bool>) {
        loop {
            if let Err(error) = self.steps(|| *stop.borrow()).await {
                tracing::error!(%error, "no payout was looked at");
            }
            if timeout(PAUSE, stop.wait_for(|stop| *stop)).await.is_ok() {
                return;
            }
        }
    }

    /// One step for each invoice that a payout may follow.
    pub async fn round(&mut self) -> Result<(), DbError> {
        self.steps(|| false).await
    }

    async fn steps(&mut self, is_over: impl Fn() -> bool) -> Result<(), DbError> {
        self.db.write(records::forget_waits)?;
        for open in records::open(self.db.conn())? {
            if is_over() {
                return Ok(());
            }
            let id = open.id;
            if let Err(error) = self.visit(open).await {
                tracing::error!(invoice = id, %error, "a payout made no step; do not pay by hand");
            }
        }
        self.memory.started = true;
        Ok(())
    }

    async fn visit(&mut self, open: Open) -> Result<(), Failure> {
        // The state may have changed since the list was read.
        let found = invoice::find(self.db.conn(), &open.nonce)?;
        let invoice = found.ok_or(DbError::Corrupt("invoice"))?;
        let mut row = Row { open, invoice };
        let state = row.invoice.state;
        if !matches!(
            state,
            State::Confirmed | State::Settling | State::FailedPayout
        ) {
            return Ok(());
        }
        if row.invoice.deployment != self.config.settlement.deployment() {
            return self.wait(&row, Wait::OtherDeployment, None);
        }
        match state {
            State::Confirmed => self.queue(&row).await,
            State::FailedPayout => {
                let queued = records::queued(self.db.conn(), row.open.id)?;
                if self.memory.started && !is_due(&queued, self.now()?) {
                    return Ok(());
                }
                self.step(&row, State::Settling)?;
                row.invoice.state = State::Settling;
                self.settle(&row).await
            }
            _ => self.settle(&row).await,
        }
    }

    fn now(&self) -> Result<i64, Failure> {
        i64::try_from((self.config.clock)()).map_err(|_| Failure::Clock)
    }

    /// Moves the invoice and says so.
    fn step(&mut self, row: &Row, to: State) -> Result<(), Failure> {
        let (id, from) = (row.open.id, row.invoice.state);
        self.db.write(|tx| moved(tx, id, from, to))?;
        tracing::info!(invoice = id, issued_at_ms = row.invoice.issued_at_ms, %from, %to, "payout");
        Ok(())
    }

    /// Stores why the invoice waits, and tells the operator when that is news or lasts long.
    fn wait(&mut self, row: &Row, why: Wait, detail: Option<&str>) -> Result<(), Failure> {
        let (id, now_ms) = (row.open.id, self.now()?);
        let write = |tx: &rusqlite::Transaction<'_>| {
            let is_news = records::wait(tx, id, why.name(), detail, now_ms)?;
            Ok::<_, DbError>((is_news, records::attempts(tx, id)?))
        };
        let (is_news, attempts) = self.db.write(write)?;
        let now = Instant::now();
        let told = self.memory.told.entry(id).or_insert(now);
        let is_long = now.duration_since(*told) >= LONG_WAIT;
        if !is_news && !is_long {
            return Ok(());
        }
        *told = now;
        let state = row.invoice.state;
        let may_be_out = attempts.iter().any(|a| a.handed_in && a.is_open);
        let (issued_at_ms, reason) = (row.invoice.issued_at_ms, why.name());
        let detail = detail.unwrap_or_default();
        if why.needs_a_person(state) || (is_long && !is_news) {
            tracing::error!(invoice = id, issued_at_ms, %state, reason, detail, may_be_out,
                "a payout waits; do not pay by hand");
        } else {
            tracing::info!(invoice = id, issued_at_ms, %state, reason, detail, may_be_out,
                "a payout waits; do not pay by hand");
        }
        Ok(())
    }

    /// Moves a `CONFIRMED` invoice to `SETTLING`, when the contract answers and both sources agree. What
    /// the contract answers changes nothing here: an invoice that is paid already takes the same way, and
    /// nothing is signed for it.
    async fn queue(&mut self, row: &Row) -> Result<(), Failure> {
        let payout = row.invoice.payout::<S>()?;
        if let Err(error) = self.config.settlement.is_settled(&payout).await {
            return self.wait(row, Wait::NoContract, Some(&error.to_string()));
        }
        match self.look(row, Purpose::Queue).await? {
            Look::Agreed => {
                let (invoice, issued_at_ms) = (row.open.id, row.invoice.issued_at_ms);
                tracing::info!(invoice, issued_at_ms, "a payout is queued");
                Ok(())
            }
            Look::Moved => Ok(()),
            Look::Waits(why) => self.wait(row, why, None),
        }
    }

    /// Asks the second source for the deep payments and then the first one for all of them. When both
    /// say the same, what `purpose` is for is written in the transaction that compares them.
    async fn look(&mut self, row: &Row, purpose: Purpose) -> Result<Look, Failure> {
        let config = Arc::clone(&self.config);
        let (params, id, account) = (&config.params, row.open.id, row.open.account);
        let birthday = config.wallet.birthday(account)?;
        let covered = covers(birthday, row.invoice.issued_height);
        let Some((tip, read_ms)) = records::tip(self.db.conn())? else {
            return Ok(Look::Waits(Wait::NoRecentScan));
        };
        if !params.tip_is_recent(read_ms, (config.clock)()) {
            return Ok(Look::Waits(Wait::NoRecentScan));
        }
        // Before the first question, so that no payment that was read earlier counts.
        let since = invoice::begin_reading(&self.db)?;
        let (stored, deep) = self.db.write(|tx| {
            let stored = invoice::stored_payments(tx, id)?;
            let all = ReadingNumber::FIRST;
            let deep = invoice::deep_payments(tx, params, id, &row.invoice, all)?;
            Ok::<_, DbError>((stored, deep))
        })?;
        if deep.is_empty() {
            return Ok(Look::Waits(Wait::FirstChanged));
        }
        if let Err(why) = self.second(&config, row, since, &deep).await? {
            return Ok(Look::Waits(why));
        }

        let mut readings = Vec::new();
        for payment in &stored {
            let number = invoice::begin_reading(&self.db)?;
            let (chain, wallet) = (&config.chain, &config.wallet);
            let answer =
                invoice::read_transaction(chain, wallet, account, &payment.txid, number, tip);
            if let Some(Ok(reading)) = question(answer).await {
                readings.push(reading);
            }
        }
        let now_ms = self.now()?;
        self.db.write(|tx| {
            let nonce = &row.invoice.nonce;
            let mut agreed = Vec::new();
            for reading in readings {
                if agrees(tx, &reading.txid, reading.place)? {
                    agreed.push(reading);
                }
            }
            let asked = stored.len();
            let applied = apply_known(tx, params, nonce, covered, since, asked, &agreed)?;
            store_reports(tx, &applied, id, now_ms)?;
            if applied.state != row.invoice.state {
                return Ok(Look::Moved);
            }
            if invoice::deep_payments(tx, params, id, &row.invoice, since)? != deep {
                return Ok(Look::Waits(Wait::FirstChanged));
            }
            match purpose {
                Purpose::Queue => {
                    records::queue(tx, id, now_ms)?;
                    moved(tx, id, State::Confirmed, State::Settling)?;
                    records::waits_no_more(tx, id)?;
                }
                Purpose::Renew => records::agreed(tx, id, now_ms)?,
            }
            Ok(Look::Agreed)
        })
    }

    /// Whether the second source has each of `deep` in the same block, and they confirm the invoice at
    /// its own tip.
    async fn second(
        &mut self,
        config: &Config<S, C, D, W>,
        row: &Row,
        number: ReadingNumber,
        deep: &[Deep],
    ) -> Result<Result<(), Wait>, Failure> {
        let source = config.second.client();
        let Some(Ok(tip)) = question(source.tip()).await else {
            return Ok(Err(Wait::SecondSilent));
        };
        let mut readings = Vec::new();
        for payment in deep {
            let (wallet, account, txid) = (&config.wallet, row.open.account, &payment.txid);
            let answer = invoice::read_transaction(source, wallet, account, txid, number, tip);
            let Some(Ok(reading)) = question(answer).await else {
                return Ok(Err(Wait::SecondSilent));
            };
            match reading.place {
                Place::Mined(height) if height == payment.height => readings.push(reading),
                Place::Mined(_) => return Ok(Err(Wait::SecondHeight)),
                Place::Mempool => return Ok(Err(Wait::SecondMempool)),
                Place::NotOnChain | Place::Gone => return Ok(Err(Wait::SecondUnknown)),
            }
        }
        let (params, invoice) = (&config.params, &row.invoice);
        let opinion = self
            .db
            .write(|tx| invoice::second_opinion(tx, params, invoice, tip, &readings))?;
        if opinion.as_deref() != Some(deep) {
            return Ok(Err(Wait::SecondNotDeep));
        }
        Ok(Ok(()))
    }

    /// One step of a queued payout.
    async fn settle(&mut self, row: &Row) -> Result<(), Failure> {
        let config = Arc::clone(&self.config);
        let (settlement, id) = (&config.settlement, row.open.id);
        let payout = row.invoice.payout::<S>()?;
        for _ in 0..PASSES {
            if !self.is_unpaid(row, &payout).await? {
                return Ok(());
            }
            let stored = records::attempts(self.db.conn(), id)?;
            let attempt = self.to_hand_in(&stored);
            match attempt {
                // Written first: whatever happens in the call, the transaction may be out after it.
                Some(attempt) => {
                    let now_ms = self.now()?;
                    self.db
                        .write(|tx| records::hand_in(tx, attempt.id, now_ms))?;
                }
                None => match self.may_sign(row, &stored).await? {
                    Next::Sign => {}
                    Next::AskAgain => continue,
                    Next::Leave => return Ok(()),
                },
            }
            let answer = settlement.settle(&payout, attempt.map(|a| &a.attempt));
            let answer = answer.await;
            if let Some(attempt) = attempt {
                self.memory.handed_in.insert(attempt.attempt.tx);
            }
            match answer {
                Ok(sent) => {
                    if !self.is_stored(row, &stored, attempt, sent)? {
                        return Ok(());
                    }
                }
                Err(not_sent) => return self.not_sent(row, &payout, attempt, not_sent).await,
            }
        }
        Ok(())
    }

    /// Asks the contract. An answer that ends the payout ends it when it is given twice, with
    /// [`FINAL_AFTER`] between them and no other one.
    async fn is_unpaid(&mut self, row: &Row, payout: &PayoutOf<S>) -> Result<bool, Failure> {
        let id = row.open.id;
        let answer = match self.config.settlement.is_settled(payout).await {
            Ok(answer) => answer,
            Err(error) => {
                self.wait(row, Wait::NoContract, Some(&error.to_string()))?;
                return Ok(false);
            }
        };
        let Some(end) = State::after_payout_answer(answer) else {
            self.memory.answered.remove(&id);
            return Ok(true);
        };
        let now = Instant::now();
        let first = self.memory.answered.get(&id).copied();
        let since = match first {
            Some((same, since)) if same == answer => since,
            _ => {
                self.memory.answered.insert(id, (answer, now));
                now
            }
        };
        if now.duration_since(since) < FINAL_AFTER {
            self.wait(row, Wait::AskedAgain, None)?;
            return Ok(false);
        }
        self.db.write(|tx| {
            records::end_all(tx, id)?;
            records::waits_no_more(tx, id)?;
            moved(tx, id, State::Settling, end)
        })?;
        self.memory.answered.remove(&id);
        self.memory.told.remove(&id);
        let issued_at_ms = row.invoice.issued_at_ms;
        if end == State::PayoutMismatch {
            tracing::error!(
                invoice = id,
                issued_at_ms,
                "the contract holds another payout for this invoice; do not pay by hand"
            );
        } else {
            tracing::info!(invoice = id, issued_at_ms, state = %end, "a payout ended");
        }
        Ok(false)
    }

    /// The transaction the adapter is to be given: the newest one without an end, or else the newest one,
    /// unless this process was told of its end. What an earlier process was told may not hold any more.
    fn to_hand_in<'a>(&self, stored: &'a [Stored]) -> Option<&'a Stored> {
        let open = stored.iter().rev().find(|a| a.is_open);
        let newest = open.or(stored.last());
        newest.filter(|a| !self.memory.ended.contains(&a.attempt.tx))
    }

    /// Whether a transaction may be signed now, as far as the worker decides it.
    async fn may_sign(&mut self, row: &Row, stored: &[Stored]) -> Result<Next, Failure> {
        let (id, now_ms) = (row.open.id, self.now()?);
        let queued = records::queued(self.db.conn(), id)?;
        if stored.len() >= MOST_ATTEMPTS {
            self.wait(row, Wait::TooMany, None)?;
            return Ok(Next::Leave);
        }
        // The reason for the setback stays the one the operator sees.
        if !is_due(&queued, now_ms) {
            return Ok(Next::Leave);
        }
        let unended = records::unended(self.db.conn(), self.config.settlement.deployment())?;
        if unended.iter().any(|tx| !self.memory.handed_in.contains(tx)) {
            self.wait(row, Wait::EarlierFirst, None)?;
            return Ok(Next::Leave);
        }
        let age = now_ms.checked_sub(queued.agreed_at_ms);
        if age.is_some_and(|age| (0..millis(AGREED_FOR)).contains(&age)) {
            return Ok(Next::Sign);
        }
        match self.look(row, Purpose::Renew).await? {
            Look::Agreed => Ok(Next::AskAgain),
            Look::Moved => Ok(Next::Leave),
            Look::Waits(why) => {
                self.wait(row, why, None)?;
                Ok(Next::Leave)
            }
        }
    }

    /// The payout has a transaction. Says whether it is stored and still has to be handed in.
    fn is_stored(
        &mut self,
        row: &Row,
        stored: &[Stored],
        handed_in: Option<&Stored>,
        sent: Sent<S::Error>,
    ) -> Result<bool, Failure> {
        let (id, now_ms) = (row.open.id, self.now()?);
        let Sent { attempt, note } = sent;
        let Some(known) = stored.iter().find(|a| a.attempt == attempt) else {
            self.db
                .write(|tx| records::store(tx, id, &attempt, now_ms))?;
            return Ok(true);
        };
        // It may be included again, whatever was said of it before.
        self.memory.ended.remove(&attempt.tx);
        if !known.is_open {
            self.db.write(|tx| records::end(tx, known.id, None))?;
        }
        if handed_in.is_none_or(|a| a.id != known.id) {
            return Ok(true);
        }
        let note = note.map(|note| note.to_string());
        self.wait(row, Wait::InFlight, note.as_deref())?;
        Ok(false)
    }

    /// The call sent nothing new for this payout.
    async fn not_sent(
        &mut self,
        row: &Row,
        payout: &PayoutOf<S>,
        attempt: Option<&Stored>,
        not_sent: NotSent<S::Error>,
    ) -> Result<(), Failure> {
        let detail = not_sent.error().map(ToString::to_string);
        let ended = match not_sent.earlier {
            Earlier::None if attempt.is_none() => None,
            // The contract was asked before this and does not know the invoice. Either its answer is
            // older, or the node contradicts itself. Nothing is signed on that.
            Earlier::Landed(receipt) if receipt.succeeded => {
                return self.wait(row, Wait::NotInContract, None);
            }
            Earlier::Landed(_) => Some((Outcome::Reverted, Wait::Reverted)),
            Earlier::CannotLand => Some((Outcome::CannotLand, Wait::CannotLand)),
            // An adapter that was given a transaction and knows of none proves nothing about it.
            Earlier::None | Earlier::Unknown => {
                return self.wait(row, Wait::Record, detail.as_deref());
            }
        };
        if let Some((outcome, why)) = ended {
            if let Some(attempt) = attempt {
                self.db
                    .write(|tx| records::end(tx, attempt.id, Some(outcome)))?;
                self.memory.ended.insert(attempt.attempt.tx);
            }
            self.set_back(row, None)?;
            return self.wait(row, why, detail.as_deref());
        }
        match not_sent.reason {
            // The contract said that the invoice is paid when the payout was tried. The next step asks.
            Reason::AskContract => self.wait(row, Wait::AskedAgain, None),
            Reason::Wait(_) => self.wait(row, Wait::Adapter, detail.as_deref()),
            Reason::NoAnswer(_) => self.wait(row, Wait::NoAnswer, detail.as_deref()),
            // No transaction of the invoice can be included, or it would have been handed in. The
            // contract is asked again, for one from outside that was included in between.
            Reason::Refused(_) => {
                if !self.is_unpaid(row, payout).await? {
                    return Ok(());
                }
                self.wait(row, Wait::Refused, detail.as_deref())?;
                self.set_back(row, Some(State::FailedPayout))
            }
        }
    }

    /// Nothing is signed for the invoice before the next wait is over, which is longer each time.
    fn set_back(&mut self, row: &Row, to: Option<State>) -> Result<(), Failure> {
        let (id, now_ms) = (row.open.id, self.now()?);
        let setbacks = records::queued(self.db.conn(), id)?.setbacks;
        let wait = millis(wait_after(setbacks));
        let from = row.invoice.state;
        self.db.write(|tx| {
            let next_try_ms = now_ms.saturating_add(wait);
            records::set_back(tx, id, setbacks.saturating_add(1), next_try_ms)?;
            to.map_or(Ok(()), |to| moved(tx, id, from, to))
        })?;
        if let Some(to) = to {
            let issued_at_ms = row.invoice.issued_at_ms;
            tracing::warn!(invoice = id, issued_at_ms, state = %to, "a payout failed; do not pay by hand");
        }
        Ok(())
    }
}

/// What a step does before it signs.
enum Next {
    Sign,
    /// Time has passed, so the contract is asked first.
    AskAgain,
    Leave,
}

/// The wait after `setbacks` earlier ones.
fn wait_after(setbacks: u32) -> Duration {
    let factor = 2u32.checked_pow(setbacks).unwrap_or(u32::MAX);
    FIRST_WAIT.saturating_mul(factor).min(MAX_WAIT)
}

/// Whether the wait of a payout is over. A time further away than the longest wait was written by a clock
/// that was wrong then or is now.
fn is_due(queued: &Queued, now_ms: i64) -> bool {
    let left = queued.next_try_ms.saturating_sub(now_ms);
    !(1..=millis(MAX_WAIT)).contains(&left)
}

fn millis(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

/// The answer to one question of a Zcash source, or `None` when it did not come in time.
async fn question<T>(asked: impl Future<Output = T>) -> Option<T> {
    timeout(QUESTION_LIMIT, asked).await.ok()
}

/// Moves a payout, whose invoice is in `from` as this worker read it. Nobody else moves it from there.
fn moved(tx: &rusqlite::Transaction<'_>, id: i64, from: State, to: State) -> Result<(), DbError> {
    if invoice::payout_move(tx, id, from, to)? {
        Ok(())
    } else {
        Err(DbError::Corrupt("state"))
    }
}
