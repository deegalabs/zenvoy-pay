//! The payout worker: it pays the merchant of every `CONFIRMED` invoice through the settlement adapter
//! (`spec/v1.md` section 3).
//!
//! [`Worker::round`] goes over every invoice that a payout may follow and does one step for each, so one
//! that waits holds no other. `facilitator serve` starts it ([`crate::serve`]).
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
//! payments in the same blocks as the first one, and the first one shows them again after that. Each
//! source has to name the same blocks before and after its other answers, and each block has to name its
//! payments among its transactions. The transaction that moves the invoice compares both sources, with
//! every deep payment that is stored then and that the wallet agrees with. The adapter is not asked for a
//! new signature on such an agreement once it is older than [`AGREED_FOR`], and none outlives the process.
//! Right before that, the payments that the sources agreed on have to confirm the invoice still, by what is
//! stored of the wallet.
//!
//! Every end is one that the payout chain cannot take back: the adapter reads the contract in a final
//! block and uses finalized state and the node's receipt to decide what became of a transaction. That a
//! final block stays is the chain's word. Reading the contract's payout record requires the node to name
//! a final block. The two answers that make an invoice `SETTLED` or `PAYOUT_MISMATCH` can be read in the
//! same one. A receipt is taken as one of the node's present chain: an address with several nodes behind
//! it can give one of another chain. Then the end of a transaction in the record can be wrong, and a
//! retry can wait longer. The payment cannot: only the contract, read in a final block, makes an invoice
//! `SETTLED`.
//!
//! What this does not cover:
//!
//! - A payment of a customer can leave the Zcash chain after both sources showed it: after its payout was
//!   signed, or within [`AGREED_FOR`] before that when the watcher did not see it yet. The depth `k` is the
//!   protection against that, and the merchant keeps the payout.
//! - A queued invoice that still needs a signature waits for a person if its payment is gone and the
//!   worker sees the loss, and the operator gets an error line: no state leads back from `SETTLING`. It
//!   goes on by itself only when the wallet has the payment in a block again, or others that confirm the
//!   invoice, and both sources agree.
//! - A tip is a height without a hash. When several servers stand behind the address of the second source,
//!   both tips can be of one and the blocks with the payments of another, on which these are less than `k`
//!   deep. The stored wallet scan has them `k` deep at that height, and both sources show the same block.
//! - The age of an agreement and the payments in the wallet are looked at when the adapter is called. It
//!   sends its node up to six requests before it signs, each with a time limit: that is short, and about
//!   two minutes at worst. What changes in that time stops nothing. The worker cannot drop a signature that
//!   it has: the adapter would keep the account's next number for it, and every other payout would wait.
//! - So a transaction that is signed and was not handed in yet is handed in later without a new look at
//!   the payment. That wait has no limit: it lasts for as long as the contract gives no answer, the watcher
//!   is not ready or its tip is too old. The payment can have left the chain by then.
//! - A clock that was set forward while the process was down shortens the wait after a setback. At most
//!   [`MOST_ATTEMPTS`] transactions are recorded all the same.
//! - A possible surplus is a hint and no account. After a reorganisation it can be too much, or missing,
//!   and after the payout is queued it may no longer be corrected.
//! - All payouts share one settler account and its order of numbers. A transaction that leaves its
//!   account nonce free at the node can block later signatures. Transactions already accepted into the
//!   pool still have to be mined in nonce order. That is a wait with a line, not a failed payout. The
//!   same holds at any time for a signed transaction that was not handed to the adapter yet, because the
//!   contract gave no answer, the watcher is not ready or its tip is too old: nothing is signed for
//!   another invoice before it. An invoice that waits for
//!   anything else holds no other.
//!
//! What only the caller of [`Worker::new`] sees is the turns of the watcher, so it says whether the watcher is
//! ready: `ready` is to hold true while the last turn of this process was good
//! ([`Turn::is_good`](crate::sync::Turn::is_good)). When nobody can set it any more it counts as false.
//! The worker checks readiness before it queues an invoice, tries a failed payout again, asks for a new
//! signature or marks a first hand-in. It checks that the tip is recent before it asks for a new signature
//! or marks a first hand-in. What changes after a check and before the write or the call that follows does
//! not stop that one. A marked transaction may be out: it is followed, also after a restart. So the worker
//! may start before the first turn. Apart from that it relies on what it reads of both sources at the time.
//!
//! What a restart finds. An attempt is stored before it is handed to the adapter, and that it is handed
//! in is stored before that is done. The call that signs sends nothing. So a transaction that is not in
//! the database was never sent, and one that was handed in counts as one that may be included, however
//! the process ended. After a start every attempt without an end is handed in again before anything is
//! signed, also for an invoice that turns out to be paid. Both Zcash sources are asked again before a
//! signature. The wait after a setback goes on, or starts again when the clock was set back. When the
//! contract holds a payment of the invoice, a transaction that was never handed in ends as never sent.
//!
//! Every line for the operator names the row of the invoice and never its nonce, a hash, a key or a
//! transaction (rule F8).

mod records;

pub(crate) use records::signed;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use hyper::Uri;
use pay_core::invoice::{Place, State};
use pay_core::params::ChainParams;
use pay_core::settlement::{
    Earlier, NotSent, PayoutOf, PayoutState, PayoutTxId, Reason, Sent, Settled, Settlement,
};
use tokio::sync::watch::Receiver;
use tokio::time::{timeout, Instant};
use zcash_watch::{AccountKeys, BlockFeed, WalletError, HASH_BYTES};

use crate::db::{Db, DbError};
use crate::invoice::{self, ApplyError, Deep, Invoice};
use crate::sync::QUESTION_LIMIT;
use crate::verify::Payment;
use crate::watch::{agrees, apply_known, covers, store_reports, Birthdays};
use records::{Open, Outcome, Stored};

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

/// A payout that waits longer than this, whatever for, is an error in the log, once in this time.
const LONG_WAIT: Duration = Duration::from_secs(60 * 60);

/// A step asks the contract, stores what was signed and hands it in: one pass for each, and one for the
/// Zcash sources before them.
const PASSES: usize = 4;

/// The two Zcash sources. Without a second one there is no worker, so without one nothing is paid.
#[derive(Debug)]
pub struct Sources<C> {
    first: C,
    second: C,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SourcesError<E> {
    #[error("the second Zcash source is the same server as the first one: one server cannot confirm itself")]
    Same,
    #[error("the address of a Zcash source is not one of a server")]
    Address,
    #[error(transparent)]
    Client(E),
}

impl<C> Sources<C> {
    /// `first` is the address of the server that the watcher reads. Both clients are made here, so the
    /// addresses that are compared are the ones that are asked. Two names for one server pass, and so do
    /// two servers of one operator.
    pub fn connect<E: std::error::Error>(
        first: &str,
        second: &str,
        client: impl Fn(&str) -> Result<C, E>,
    ) -> Result<Self, SourcesError<E>> {
        let one = server(first).ok_or(SourcesError::Address)?;
        let two = server(second).ok_or(SourcesError::Address)?;
        if one == two {
            return Err(SourcesError::Same);
        }
        Ok(Self {
            first: client(first).map_err(SourcesError::Client)?,
            second: client(second).map_err(SourcesError::Client)?,
        })
    }

    pub fn first(&self) -> &C {
        &self.first
    }

    pub fn second(&self) -> &C {
        &self.second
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
pub struct Config<S, C, W> {
    pub params: ChainParams,
    pub settlement: S,
    pub sources: Sources<C>,
    pub wallet: W,
    /// In milliseconds since the Unix epoch.
    pub clock: Box<dyn Fn() -> u64 + Send + Sync>,
}

const WAITS: &str = "a payout waits; do not pay by hand";

/// Why an invoice that is to be paid is not paid yet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    OtherDeployment,
    NotReady,
    NoContract,
    NoRecentScan,
    SecondSilent,
    SecondUnknown,
    SecondMempool,
    SecondBlock,
    SecondChanged,
    SecondNotDeep,
    FirstSilent,
    FirstChanged,
    FirstNotInWallet,
    PaymentsChanged,
    NotInWallet,
    NoneHeld,
    AskedAgain,
    PaidAndOpen,
    OtherAndOpen,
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
            Self::NotReady => "the watcher's last turn did not end well, or there was none yet",
            Self::NoContract => "no answer could be read from the contract",
            Self::NoRecentScan => "the watcher stored no chain tip a short time ago",
            Self::SecondSilent => "the second Zcash source gave no answer",
            Self::SecondUnknown => "the second Zcash source does not have the payment",
            Self::SecondMempool => "the second Zcash source has the payment in no block",
            Self::SecondBlock => "the second Zcash source has the payment in another block",
            Self::SecondChanged => "the answers of the second Zcash source do not fit each other",
            Self::SecondNotDeep => "the payment is not deep enough at the second Zcash source",
            Self::FirstSilent => "the first Zcash source gave no answer after the second one",
            Self::FirstChanged => "the first Zcash source did not show the same payments again",
            Self::FirstNotInWallet => "the first Zcash answers disagree with the wallet",
            Self::PaymentsChanged => "the deep payments changed while the sources were asked",
            Self::NotInWallet => "the wallet's deep payments no longer confirm the invoice",
            Self::NoneHeld => {
                "no agreement of the Zcash sources held until the payout was to be signed"
            }
            Self::AskedAgain => "the contract holds a payment and is asked once more",
            Self::PaidAndOpen => {
                "the merchant is paid, and another transaction of the invoice may still be included"
            }
            Self::OtherAndOpen => {
                "the contract holds another payout, and a transaction of the invoice may still be included"
            }
            Self::EarlierFirst => "a signed transaction of another invoice goes first",
            Self::InFlight => "its transaction waits for a block, or for that block to be final",
            Self::NotInContract => {
                "its transaction is in a block and the contract does not know it"
            }
            Self::Reverted => "its transaction was reverted",
            Self::CannotLand => "its account nonce was used and the transaction can no longer be included",
            Self::Refused => "the payout is refused",
            Self::Adapter => "the settlement adapter is waiting",
            Self::NoAnswer => "the node gave no answer that can be used",
            Self::Record => "the stored transaction cannot be proven",
            Self::TooMany => "as many transactions were recorded as may be: a person has to look at it",
        }
    }

    /// What the operator is told when only a person can end it. In `SETTLING` that is also a payment that
    /// is not where it was: no state leads back from there.
    const fn for_a_person(self, state: State) -> Option<&'static str> {
        match self {
            Self::OtherDeployment | Self::Record | Self::TooMany => Some(WAITS),
            Self::SecondUnknown
            | Self::SecondMempool
            | Self::SecondBlock
            | Self::FirstChanged
            | Self::FirstNotInWallet
            | Self::PaymentsChanged
            | Self::NotInWallet
                if matches!(state, State::Settling) =>
            {
                Some(
                    "a payout waits and nothing more is signed for it: check the payment of the invoice \
                    on the Zcash chain; do not pay by hand",
                )
            }
            _ => None,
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

/// What both Zcash sources said the same of.
struct Agreement {
    /// When they were asked. Not from a clock that can be set, so it is never younger than it is.
    asked_at: Instant,
    payments: Vec<Deep>,
}

impl Agreement {
    /// Whether they were asked for this payment and have it in the block where it is stored now.
    fn covers(&self, payment: &Payment) -> bool {
        let is_it =
            |p: &Deep| p.txid == payment.txid && payment.paid.place == Place::Mined(p.height);
        self.payments.iter().any(is_it)
    }
}

/// What this process learned. A new process learns it again.
#[derive(Default)]
struct Memory {
    /// The transactions that the adapter of this process was given.
    handed_in: HashSet<PayoutTxId>,
    /// What both Zcash sources agreed on last, by the row of the invoice.
    agreed: HashMap<i64, Agreement>,
    /// When the wait after the last setback is over.
    next_try: HashMap<i64, Instant>,
    /// The first of two answers that end a payout, by the row of the invoice.
    answered: HashMap<i64, (PayoutState, Instant)>,
    /// Since when the payout waits, for one reason or another, or when an error last said so.
    told: HashMap<i64, Instant>,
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
pub struct Worker<S, C, W> {
    config: Arc<Config<S, C, W>>,
    db: Db,
    ready: Receiver<bool>,
    memory: Memory,
}

/// An invoice and where it is stored.
struct Row {
    open: Open,
    invoice: Invoice,
}

/// The last value stays when the one who set it is gone, so that is asked too.
fn is_ready(ready: &Receiver<bool>) -> bool {
    ready.has_changed().is_ok() && *ready.borrow()
}

impl<S, C, W> Worker<S, C, W>
where
    S: Settlement,
    C: BlockFeed + Sync,
    W: AccountKeys + Birthdays + Sync,
{
    /// While `ready` does not hold true, nothing new is paid (see above).
    pub fn new(config: Arc<Config<S, C, W>>, db: Db, ready: Receiver<bool>) -> Self {
        Self {
            config,
            db,
            ready,
            memory: Memory::default(),
        }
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
                // None of its transactions is open, so nothing is to be handed in before that.
                if !self.is_due(row.open.id)? {
                    return Ok(());
                }
                if !is_ready(&self.ready) {
                    return self.wait(&row, Wait::NotReady, None);
                }
                self.try_again(&row)?;
                row.invoice.state = State::Settling;
                self.settle(&row).await
            }
            _ => self.settle(&row).await,
        }
    }

    fn now(&self) -> Result<i64, Failure> {
        i64::try_from((self.config.clock)()).map_err(|_| Failure::Clock)
    }

    fn try_again(&mut self, row: &Row) -> Result<(), Failure> {
        let (id, from) = (row.open.id, row.invoice.state);
        self.db.write(|tx| moved(tx, id, from, State::Settling))?;
        let issued_at_ms = row.invoice.issued_at_ms;
        tracing::info!(
            invoice = id,
            issued_at_ms,
            "a payout is tried again; do not pay by hand"
        );
        Ok(())
    }

    /// Whether the wait after the last setback is over. A new process goes on with what is left of it by
    /// the clock. When that is more than the whole wait, the clock was set back, and the wait starts again.
    fn is_due(&mut self, id: i64) -> Result<bool, Failure> {
        let now = Instant::now();
        if let Some(until) = self.memory.next_try.get(&id) {
            return Ok(now >= *until);
        }
        let queued = records::queued(self.db.conn(), id)?;
        let whole = queued
            .setbacks
            .checked_sub(1)
            .map_or(Duration::ZERO, wait_after);
        let left = queued.next_try_ms.saturating_sub(self.now()?);
        let left = Duration::from_millis(u64::try_from(left).unwrap_or(0)).min(whole);
        self.memory.next_try.insert(id, now + left);
        Ok(left.is_zero())
    }

    /// Stores why the invoice waits, and tells the operator when that is news or lasts long. `detail` is
    /// text of the adapter, which this worker does not vouch for: it is stored and never logged.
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
        let state = row.invoice.state;
        let may_be_out = attempts.iter().any(|a| a.handed_in && a.is_open);
        let (issued_at_ms, reason) = (row.invoice.issued_at_ms, why.name());
        let signed = attempts.len();
        let for_a_person = why.for_a_person(state);
        if for_a_person.is_some() || is_long {
            *told = now;
            let text = for_a_person.unwrap_or(WAITS);
            tracing::error!(invoice = id, issued_at_ms, %state, reason, signed, may_be_out, "{text}");
        } else {
            tracing::info!(invoice = id, issued_at_ms, %state, reason, signed, may_be_out, "{WAITS}");
        }
        Ok(())
    }

    /// Moves a `CONFIRMED` invoice to `SETTLING`, when the contract answers and both sources agree. What
    /// the contract answers changes nothing here: an invoice that is paid already takes the same way, and
    /// nothing is signed for it.
    async fn queue(&mut self, row: &Row) -> Result<(), Failure> {
        if !is_ready(&self.ready) {
            return self.wait(row, Wait::NotReady, None);
        }
        let payout = row.invoice.payout::<S>()?;
        if let Err(error) = self.config.settlement.is_settled(&payout).await {
            return self.wait(row, Wait::NoContract, Some(&error.to_string()));
        }
        match self.look(row, Purpose::Queue).await? {
            Look::Agreed => {
                let (invoice, issued_at_ms) = (row.open.id, row.invoice.issued_at_ms);
                tracing::info!(
                    invoice,
                    issued_at_ms,
                    "a payout is queued; do not pay by hand"
                );
                Ok(())
            }
            Look::Moved => Ok(()),
            Look::Waits(why) => self.wait(row, why, None),
        }
    }

    /// Why no transaction may go out for the first time now, as far as the watcher is asked.
    fn not_now(&self) -> Result<Option<Wait>, DbError> {
        if !is_ready(&self.ready) {
            return Ok(Some(Wait::NotReady));
        }
        let tip = self.recent_tip()?;
        Ok(tip.is_none().then_some(Wait::NoRecentScan))
    }

    /// The chain tip that the watcher stored, when it read it a short while ago.
    fn recent_tip(&self) -> Result<Option<u32>, DbError> {
        let (params, now_ms) = (&self.config.params, (self.config.clock)());
        let tip = records::tip(self.db.conn())?;
        let tip = tip.filter(|(_, read_ms)| params.tip_is_recent(*read_ms, now_ms));
        Ok(tip.map(|(tip, _)| tip))
    }

    /// Asks the second source for the deep payments and then the first one for all of them. When both
    /// say the same, what `purpose` is for is written in the transaction that compares them.
    async fn look(&mut self, row: &Row, purpose: Purpose) -> Result<Look, Failure> {
        let config = Arc::clone(&self.config);
        let (params, id, account) = (&config.params, row.open.id, row.open.account);
        let birthday = config.wallet.birthday(account)?;
        let covered = covers(birthday, row.invoice.issued_height);
        let Some(tip) = self.recent_tip()? else {
            return Ok(Look::Waits(Wait::NoRecentScan));
        };
        let asked_at = Instant::now();
        let (stored, deep, confirms) = self.db.write(|tx| {
            let stored = invoice::marked_payments(tx, id)?;
            let deep = invoice::deep_payments(tx, params, id, &row.invoice)?;
            let confirms = invoice::confirms(tx, params, &row.invoice, stored.clone())?;
            Ok::<_, ApplyError>((stored, deep, confirms))
        })?;
        // Then no answer of a source would help.
        if !confirms {
            return Ok(Look::Waits(Wait::NotInWallet));
        }
        let blocks = match self.second(&config, row, &deep).await? {
            Ok(blocks) => blocks,
            Err(why) => return Ok(Look::Waits(why)),
        };

        // After the last answer of the second source, so that nothing that was read before it counts.
        let since = invoice::begin_reading(&self.db)?;
        let chain = config.sources.first();
        let before = blocks_with(chain, &deep).await;
        let mut readings = Vec::new();
        for payment in &stored {
            let number = invoice::begin_reading(&self.db)?;
            let (wallet, txid) = (&config.wallet, &payment.txid);
            let answer = invoice::read_transaction(chain, wallet, account, txid, number, tip);
            if let Some(Ok(reading)) = question(answer).await {
                readings.push(reading);
            }
        }
        let is_silent = readings.len() < stored.len();
        let after = blocks_with(chain, &deep).await;
        let now_ms = self.now()?;
        let look = self.db.write(|tx| {
            let nonce = &row.invoice.nonce;
            let mut agreed = Vec::new();
            for reading in readings {
                if agrees(tx, &reading.txid, reading.place)? {
                    agreed.push(reading);
                }
            }
            let asked = stored.len();
            let every = invoice::every_payment_is_read(tx, id, since, asked, &agreed)?;
            let applied = apply_known(tx, params, nonce, covered, since, every, &agreed)?;
            store_reports(tx, &applied, id, now_ms)?;
            if applied.state != row.invoice.state {
                return Ok(Look::Moved);
            }
            let first_blocks = match both(before, after) {
                Err(Unfit::Silent) => return Ok(Look::Waits(Wait::FirstSilent)),
                _ if is_silent => return Ok(Look::Waits(Wait::FirstSilent)),
                Err(Unfit::NoFit) => return Ok(Look::Waits(Wait::FirstChanged)),
                Ok(first_blocks) => first_blocks,
            };
            // Every one has to agree with what the wallet has now.
            if agreed.len() < asked {
                return Ok(Look::Waits(Wait::FirstNotInWallet));
            }
            // One that was stored since was asked for at no source.
            if invoice::deep_payments(tx, params, id, &row.invoice)? != deep {
                return Ok(Look::Waits(Wait::PaymentsChanged));
            }
            if first_blocks != blocks {
                return Ok(Look::Waits(Wait::SecondBlock));
            }
            // The sources took their time.
            if !is_ready(&self.ready) {
                return Ok(Look::Waits(Wait::NotReady));
            }
            if purpose == Purpose::Queue {
                records::queue(tx, id, now_ms)?;
                moved(tx, id, State::Confirmed, State::Settling)?;
                records::waits_no_more(tx, id)?;
            }
            Ok::<_, Failure>(Look::Agreed)
        })?;
        if matches!(look, Look::Agreed) {
            let payments = deep;
            self.memory
                .agreed
                .insert(id, Agreement { asked_at, payments });
        }
        Ok(look)
    }

    /// The blocks in which the second source has `deep`, when it has each one at the same height and they
    /// confirm the invoice at the lower of the two tips that it names before and after that. Nothing shows
    /// that a tip is of the server that gave the blocks.
    async fn second(
        &mut self,
        config: &Config<S, C, W>,
        row: &Row,
        deep: &[Deep],
    ) -> Result<Result<Hashes, Wait>, Failure> {
        let number = invoice::begin_reading(&self.db)?;
        let source = config.sources.second();
        let Some(Ok(tip)) = question(source.tip()).await else {
            return Ok(Err(Wait::SecondSilent));
        };
        let before = blocks_with(source, deep).await;
        let mut readings = Vec::new();
        for payment in deep {
            let (wallet, account, txid) = (&config.wallet, row.open.account, &payment.txid);
            let answer = invoice::read_transaction(source, wallet, account, txid, number, tip);
            let Some(Ok(reading)) = question(answer).await else {
                return Ok(Err(Wait::SecondSilent));
            };
            match reading.place {
                Place::Mined(height) if height == payment.height => readings.push(reading),
                Place::Mined(_) => return Ok(Err(Wait::SecondBlock)),
                Place::Mempool => return Ok(Err(Wait::SecondMempool)),
                Place::NotOnChain | Place::Gone => return Ok(Err(Wait::SecondUnknown)),
            }
        }
        let blocks = match both(before, blocks_with(source, deep).await) {
            Ok(blocks) => blocks,
            Err(Unfit::Silent) => return Ok(Err(Wait::SecondSilent)),
            Err(Unfit::NoFit) => return Ok(Err(Wait::SecondChanged)),
        };
        // Each tip can be the one of another server behind the address.
        let Some(Ok(last)) = question(source.tip()).await else {
            return Ok(Err(Wait::SecondSilent));
        };
        let tip = tip.min(last);
        let (params, invoice) = (&config.params, &row.invoice);
        let opinion = self
            .db
            .write(|tx| invoice::second_opinion(tx, params, invoice, tip, &readings))?;
        if opinion.as_deref() != Some(deep) {
            return Ok(Err(Wait::SecondNotDeep));
        }
        Ok(Ok(blocks))
    }

    /// One step of a queued payout.
    async fn settle(&mut self, row: &Row) -> Result<(), Failure> {
        let id = row.open.id;
        let payout = row.invoice.payout::<S>()?;
        for _ in 0..PASSES {
            if !self.is_unpaid(row, &payout).await? {
                return Ok(());
            }
            let stored = records::attempts(self.db.conn(), id)?;
            // An end is final, so only one without an end can still be included.
            let attempt = stored.iter().rev().find(|a| a.is_open);
            // One that was never handed in is not out yet, so it is as new as one that is not signed.
            if attempt.is_some_and(|attempt| !attempt.handed_in) {
                if let Some(why) = self.not_now()? {
                    return self.wait(row, why, None);
                }
            }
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
            match self.ask_to_settle(&payout, attempt).await {
                Ok(sent) => {
                    if !self.is_stored(row, &stored, attempt, sent)? {
                        return Ok(());
                    }
                }
                Err(not_sent) => return self.not_sent(row, &payout, attempt, not_sent).await,
            }
        }
        // Each other way out of a pass has its reason. Here every pass made an agreement that did not hold
        // until the next one: it was too old by then, or other payments confirm the invoice now.
        self.wait(row, Wait::NoneHeld, None)
    }

    /// The one call that pays. The adapter knows the transaction it was given from then on.
    async fn ask_to_settle(
        &mut self,
        payout: &PayoutOf<S>,
        attempt: Option<&Stored>,
    ) -> Settled<S> {
        let config = Arc::clone(&self.config);
        let settlement = &config.settlement;
        let attempt = attempt.map(|a| &a.attempt);
        let answer = settlement.settle(payout, attempt).await;
        self.memory.handed_in.extend(attempt.map(|a| a.tx));
        answer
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
        if self.is_one_open(row, payout).await? {
            let why = match end {
                State::PayoutMismatch => Wait::OtherAndOpen,
                _ => Wait::PaidAndOpen,
            };
            self.wait(row, why, None)?;
            return Ok(false);
        }
        self.db.write(|tx| {
            records::never_sent(tx, id)?;
            records::waits_no_more(tx, id)?;
            moved(tx, id, State::Settling, end)
        })?;
        self.memory.answered.remove(&id);
        self.memory.told.remove(&id);
        self.memory.agreed.remove(&id);
        self.memory.next_try.remove(&id);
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

    /// Whether a transaction of a paid invoice may still be included. Each one that was handed in is
    /// handed in again, so that the adapter knows its account nonce and sends its bytes when the node lost
    /// them: the contract refuses them, and that is their end.
    async fn is_one_open(&mut self, row: &Row, payout: &PayoutOf<S>) -> Result<bool, Failure> {
        let stored = records::attempts(self.db.conn(), row.open.id)?;
        for attempt in stored.iter().filter(|a| a.is_open && a.handed_in) {
            let outcome = match self.ask_to_settle(payout, Some(attempt)).await {
                Ok(_) => return Ok(true),
                Err(not_sent) => match (not_sent.earlier, not_sent.reason) {
                    (Earlier::Landed(receipt), _) if !receipt.succeeded => Outcome::Reverted,
                    (Earlier::CannotLand, _) => Outcome::CannotLand,
                    (Earlier::Landed(_), _) | (_, Reason::AskContract) => Outcome::Paid,
                    // The contract has the last word on the invoice, so this does not hold it.
                    (Earlier::None | Earlier::Unknown, _) => {
                        tracing::error!(
                            invoice = row.open.id,
                            issued_at_ms = row.invoice.issued_at_ms,
                            "a transaction of a paid invoice cannot be proven; do not pay by hand"
                        );
                        Outcome::NotProven
                    }
                },
            };
            self.db
                .write(|tx| records::end(tx, attempt.id, Some(outcome)))?;
        }
        Ok(false)
    }

    /// Whether a transaction may be signed now, as far as the worker decides it.
    async fn may_sign(&mut self, row: &Row, stored: &[Stored]) -> Result<Next, Failure> {
        let id = row.open.id;
        if stored.len() >= MOST_ATTEMPTS {
            self.wait(row, Wait::TooMany, None)?;
            return Ok(Next::Leave);
        }
        // The reason for the setback stays the one the operator sees.
        if !self.is_due(id)? {
            return Ok(Next::Leave);
        }
        // Asked for here too: an agreement of the sources can be older than the last turn.
        if let Some(why) = self.not_now()? {
            self.wait(row, why, None)?;
            return Ok(Next::Leave);
        }
        let unended = records::unended(self.db.conn(), self.config.settlement.deployment())?;
        if unended.iter().any(|tx| !self.memory.handed_in.contains(tx)) {
            self.wait(row, Wait::EarlierFirst, None)?;
            return Ok(Next::Leave);
        }
        let agreed = self.memory.agreed.get(&id);
        if let Some(agreed) = agreed.filter(|a| a.asked_at.elapsed() < AGREED_FOR) {
            let (params, invoice) = (&self.config.params, &row.invoice);
            let still_confirms = self.db.write(|tx| {
                let mut payments = invoice::marked_payments(tx, id)?;
                payments.retain(|payment| agreed.covers(payment));
                invoice::confirms(tx, params, invoice, payments)
            })?;
            if still_confirms {
                return Ok(Next::Sign);
            }
            // Others may confirm it, and nobody asked the sources for those.
            self.memory.agreed.remove(&id);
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
        // The adapter says that it may be included, so the node took back an end. The later word counts.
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
            // The contract was paid since it was asked, maybe by this transaction. The next step asks.
            Earlier::Unknown if matches!(not_sent.reason, Reason::AskContract) => {
                return self.wait(row, Wait::AskedAgain, None);
            }
            // An adapter that was given a transaction and knows of none proves nothing about it.
            Earlier::None | Earlier::Unknown => {
                return self.wait(row, Wait::Record, detail.as_deref());
            }
        };
        if let Some((outcome, why)) = ended {
            let end = attempt.map(|attempt| (attempt.id, outcome));
            self.set_back(row, end, None)?;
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
                self.set_back(row, None, Some(State::FailedPayout))
            }
        }
    }

    /// Nothing is signed for the invoice before the next wait is over, which is longer each time. The end
    /// of the transaction that leads to it is written with it, so no process finds the one alone.
    fn set_back(
        &mut self,
        row: &Row,
        end: Option<(i64, Outcome)>,
        to: Option<State>,
    ) -> Result<(), Failure> {
        let (id, now_ms) = (row.open.id, self.now()?);
        let setbacks = records::queued(self.db.conn(), id)?.setbacks;
        let wait = wait_after(setbacks);
        let from = row.invoice.state;
        self.db.write(|tx| {
            if let Some((attempt, outcome)) = end {
                records::end(tx, attempt, Some(outcome))?;
            }
            let next_try_ms = now_ms.saturating_add(millis(wait));
            records::set_back(tx, id, setbacks.saturating_add(1), next_try_ms)?;
            to.map_or(Ok(()), |to| moved(tx, id, from, to))
        })?;
        self.memory.next_try.insert(id, Instant::now() + wait);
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

fn millis(time: Duration) -> i64 {
    i64::try_from(time.as_millis()).unwrap_or(i64::MAX)
}

/// The hash of each block that holds a payment, by its height.
type Hashes = BTreeMap<u32, [u8; HASH_BYTES]>;

/// Why the blocks of a source prove no place of a payment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Unfit {
    /// It did not give each of them.
    Silent,
    /// One does not hold its payment, or the source has another block there now.
    NoFit,
}

/// The blocks that `source` has at the heights of `deep`, when each one holds its payments. A block comes
/// with its hash and the ids of its transactions in one answer, so the two are of the same block, whoever
/// gave the answers about the transactions.
async fn blocks_with<C: BlockFeed>(source: &C, deep: &[Deep]) -> Result<Hashes, Unfit> {
    let mut found = Hashes::new();
    let mut fits = true;
    for height in deep.iter().map(|p| p.height).collect::<BTreeSet<_>>() {
        let answer = question(source.blocks(height..=height)).await;
        let blocks = answer.and_then(Result::ok).ok_or(Unfit::Silent)?;
        let block = blocks.iter().find(|b| b.height == u64::from(height));
        let block = block.ok_or(Unfit::Silent)?;
        let hash = block.hash.as_slice().try_into();
        found.insert(height, hash.map_err(|_| Unfit::Silent)?);
        let ids: HashSet<&[u8]> = block.vtx.iter().map(|t| t.txid.as_slice()).collect();
        let mut here = deep.iter().filter(|p| p.height == height);
        fits &= here.all(|p| ids.contains(p.txid.as_slice()));
    }
    if fits {
        Ok(found)
    } else {
        Err(Unfit::NoFit)
    }
}

/// The blocks of a source, when they are the same `before` and `after` its other answers.
fn both(before: Result<Hashes, Unfit>, after: Result<Hashes, Unfit>) -> Result<Hashes, Unfit> {
    match (before, after) {
        (Err(Unfit::Silent), _) | (_, Err(Unfit::Silent)) => Err(Unfit::Silent),
        (Ok(before), Ok(after)) if before == after => Ok(after),
        _ => Err(Unfit::NoFit),
    }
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
