//! One step of the watcher: the transactions the wallet found and the payments known already are read
//! again and applied to their invoices (`spec/v1.md` section 3).
//!
//! The wallet's list says which transactions to read and nothing more. What they pay is read from
//! their bytes ([`invoice::read_transaction`]) and decided by [`invoice::apply`]. A step does not
//! ask for the mempool: a payment is found when the wallet finds it in a block. A finder of other
//! transactions belongs beside [`Step::detection`], with a [`Reading`] for [`Step::store`].
//!
//! A step has two parts, first the wallet's list and then the known payments, and a part of its time is only
//! for the second. Each asks for as many as its time allows. The transactions of the list have their turn in
//! the order in which they came on the list or last had it. The invoices have theirs in the order in which
//! their first payment was stored or they last had it.
//!
//! Two heights are kept. `scanned_height` is what the wallet says. `decided_height` alone closes
//! invoices. The first write of a step puts it below the lowest transaction of the wallet's list that was
//! not applied with the account of every merchant, and the second below the lowest that this step could
//! not apply. So while an account is missing, the second write decides the block of such a transaction
//! when the step could read it again and left no lower one. No invoice of that account is closed by it,
//! since an invoice closes only while its account is covered.
//!
//! The wallet is asked for its whole list in every step. So what is kept of the transactions that were
//! applied is always true of the wallet that is there now, also when its file is another one than in the
//! step before: what is not on the list is let go, and what is new on it is applied, however old it is.
//!
//! A step writes the heights before it reads a payment, so that every payment is as deep as the wallet
//! is now, and `decided_height` rises after that. An invoice whose payments, in the blocks they are
//! stored with, are not deep at the new heights, or not where the new list has them, is not `CONFIRMED`
//! any more once these are written, also when the step stops there.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::time::Duration;

use pay_core::invoice::{Place, State};
use pay_core::memo;
use pay_core::params::{ChainParams, InvoiceHeights};
use rusqlite::{
    named_params, params, params_from_iter, Connection, OptionalExtension, Transaction,
};
use tokio::time::{timeout_at, Instant};
use zcash_watch::{
    AccountKeys, ChainSource, Detected, SourceError, ViewingKey, Wallet, WalletError, WalletScan,
    TXID_BYTES,
};

use crate::db::{found_zat, Db, DbError, IS_FOUND, NOT_REFUSED};
use crate::invoice::{self, Applied, ApplyError, ReadError};
use crate::verify::{
    mined_height, CheckError, Reading, ReadingNumber, Report, ReportReason, MAX_STORED,
};

/// The pool of a report about one output that a payment could be made with.
const PAYMENT_POOL: &str = "payment";
/// The pool of a report about outputs in any other pool.
const OTHER_POOL: &str = "other";
/// The pool and the action of a report about a transaction as a whole.
const WHOLE: (&str, i64) = ("transaction", -1);

/// The height from which the wallet scans each account.
pub trait Birthdays {
    fn birthday(&self, account: u32) -> Result<Option<u32>, WalletError>;
}

/// Whether an account that is scanned from `birthday` on is scanned for all of the time of an invoice
/// that was issued at `issued`: the `covered` of [`invoice::apply`].
pub(crate) fn covers(birthday: Option<u32>, issued: u32) -> bool {
    birthday.is_some_and(|birthday| birthday <= issued)
}

impl Birthdays for Wallet {
    fn birthday(&self, account: u32) -> Result<Option<u32>, WalletError> {
        Wallet::birthday(self, account)
    }
}

/// An account that at least one merchant is paid in.
#[derive(Debug, Clone)]
struct Account {
    key: ViewingKey,
    birthday: Option<u32>,
}

/// What the wallet had of some accounts when it was asked: their keys, and the heights they are scanned
/// from. Whoever reads payments without the wallet file uses it.
#[derive(Debug, Clone, Default)]
pub struct WalletAccounts(BTreeMap<u32, Account>);

impl WalletAccounts {
    /// Those of `accounts` that `wallet` has.
    pub fn of(
        wallet: &(impl AccountKeys + Birthdays),
        accounts: impl IntoIterator<Item = u32>,
    ) -> Result<Self, WalletError> {
        let mut there = BTreeMap::new();
        for account in accounts {
            if let Some(key) = wallet.viewing_key(account)? {
                let birthday = wallet.birthday(account)?;
                there.insert(account, Account { key, birthday });
            }
        }
        Ok(Self(there))
    }

    fn has(&self, account: u32) -> bool {
        self.0.contains_key(&account)
    }
}

impl AccountKeys for WalletAccounts {
    fn viewing_key(&self, account: u32) -> Result<Option<ViewingKey>, WalletError> {
        Ok(self.0.get(&account).map(|account| account.key.clone()))
    }
}

impl Birthdays for WalletAccounts {
    fn birthday(&self, account: u32) -> Result<Option<u32>, WalletError> {
        Ok(self.0.get(&account).and_then(|account| account.birthday))
    }
}

/// What the wallet says before a step. The step itself does not hold the wallet.
#[derive(Debug, Clone)]
pub struct Seen {
    scanned: Option<u32>,
    /// Every transaction that the wallet found and has in a block.
    listed: Vec<Detected>,
    accounts: WalletAccounts,
    /// Whether the wallet has the account of every merchant row.
    every_account: bool,
}

/// When a step runs.
#[derive(Debug, Clone, Copy)]
pub struct Round {
    pub now_ms: i64,
    /// Whether the wallet was at the tip a moment before ([`zcash_watch::Progress::at_tip`]). While
    /// it is not, the tip may be any number of blocks above it.
    pub at_tip: bool,
    /// No answer in the first part of the step is waited for after this. What is left until `until` is
    /// for the known payments.
    pub listed_until: Instant,
    /// No answer of the source is waited for after this.
    pub until: Instant,
    /// How long one answer may take. After it the question counts as one without an answer, and the
    /// step goes on with the next one.
    pub question: Duration,
}

/// Why a transaction was not applied.
#[derive(Debug, thiserror::Error)]
pub enum Why {
    #[error(transparent)]
    Read(#[from] ReadError),
    #[error("the time for such questions was over before it was asked for")]
    NotAsked,
    #[error("the time for such questions ended before the answer came")]
    OutOfTime,
    #[error("the wallet and the source give it another place")]
    OtherPlace,
    #[error(transparent)]
    Check(#[from] CheckError),
}

/// A transaction that was not applied. When the wallet lists it, `decided_height` stays below it.
#[derive(Debug)]
pub struct Left {
    pub txid: [u8; TXID_BYTES],
    /// The height the wallet lists it at, or `None` for a known payment that was to be read again.
    pub listed: Option<u32>,
    pub why: Why,
}

/// What a step did.
#[derive(Debug, Default)]
pub struct Outcome {
    pub scanned: Option<u32>,
    pub decided: Option<u32>,
    pub tip: u32,
    /// Transactions of the wallet's list that were applied, those that pay nothing too.
    pub applied: usize,
    pub left: Vec<Left>,
    /// The row ids of the watched invoices that cannot close, because the wallet does not scan the
    /// merchant's account from their height of issue on. They are here in every step, for the operator:
    /// `reported` has no row for them, as there is no transaction to name.
    pub not_covered: Vec<i64>,
    /// The refused invoices of which this step found out that they are paid. Each is here in one step only.
    pub refused_paid: Vec<RefusedPaid>,
    /// Rows this step added to `reported` or changed there.
    pub reported: usize,
}

/// An invoice that was refused after a restore ([`crate::restore`]) and has a payment, for the operator. The
/// payer can have been served before the restore: nothing here says so. It names no transaction: the log of
/// the service does not hold what a payment can be found by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefusedPaid {
    /// The row of the invoice.
    pub row: i64,
    /// The row of its merchant.
    pub merchant_row: i64,
    /// The state of the invoice after the step.
    pub state: State,
    pub amount_zat: u64,
    /// What all its payments pay now, as in [`crate::db::Refused`]. More can follow.
    pub found_zat: u64,
}

#[derive(Debug, thiserror::Error)]
pub enum StepError {
    #[error("the chain tip: {0}")]
    Tip(#[from] SourceError),
    #[error("the source did not give the chain tip in time")]
    OutOfTime,
    #[error("the tip of the source is block {tip}, below block {scanned} the wallet scanned")]
    TipBelow { tip: u32, scanned: u32 },
    #[error("the tip of the source is block {tip}, too far above block {scanned} the wallet scanned a moment before")]
    TipAbove { tip: u32, scanned: u32 },
    #[error("the wallet: {0}")]
    Wallet(#[from] WalletError),
    #[error(transparent)]
    Db(#[from] DbError),
    /// What was found out about one item could not be written or read. The next step begins with another.
    #[error("{item}: {error}")]
    At { item: Item, error: DbError },
}

/// What a step was at when the database failed. It names no transaction id: the log of the service does
/// not hold what a payment can be found by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Item {
    /// A transaction that the wallet has in the block of this height.
    Listed(u32),
    /// The row of an invoice.
    Invoice(i64),
    /// The wallet's list and the heights, at this chain tip.
    Heights(u32),
    /// The invoices that were refused after a restore and have a payment.
    Refused,
}

impl std::fmt::Display for Item {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Listed(height) => {
                write!(f, "a transaction that the wallet has in block {height}")
            }
            Self::Invoice(id) => write!(f, "invoice {id}"),
            Self::Heights(tip) => write!(f, "the list and the heights at the chain tip {tip}"),
            Self::Refused => write!(f, "the refused invoices that have a payment"),
        }
    }
}

impl StepError {
    /// The same error with what the step was at, when it is one of the database.
    fn at(self, item: Item) -> Self {
        match self {
            Self::Db(error) => Self::At { item, error },
            other => other,
        }
    }

    /// Whether a row is there that this program cannot read. No later step could.
    pub fn unreadable(&self) -> Option<&'static str> {
        match self {
            Self::Db(DbError::Corrupt(what))
            | Self::At {
                error: DbError::Corrupt(what),
                ..
            } => Some(what),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for StepError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Db(error.into())
    }
}

/// Reads what a step needs of the wallet.
pub fn look<W: WalletScan + AccountKeys + Birthdays>(
    db: &Db,
    wallet: &W,
) -> Result<Seen, StepError> {
    let of_merchants = merchant_accounts(db)?;
    let accounts = WalletAccounts::of(wallet, of_merchants.iter().copied())?;
    let every_account = of_merchants.iter().all(|account| accounts.has(*account));
    Ok(Seen {
        scanned: wallet.fully_scanned()?,
        listed: wallet.detected_since(0)?,
        accounts,
        every_account,
    })
}

/// Writes how far the chain was read, applies what the wallet found, and reads the payments of every
/// watched invoice again, in this order.
///
/// Nothing is written when the tip cannot be true for this wallet. A transaction that could not be read
/// is left as it was, and the others go on. An invoice with such a payment can move up to `SEEN` or
/// `CONFIRMED` only by payments that were read. After its lifetime it can be closed or go to a review
/// without them.
pub async fn step<S: ChainSource + Sync>(
    db: &mut Db,
    params: &ChainParams,
    source: &S,
    seen: &Seen,
    round: Round,
) -> Result<Outcome, StepError> {
    let tip = round.ask(round.listed_until, source.tip()).await;
    let tip = tip.map_err(|_| StepError::OutOfTime)??;
    if let Some(scanned) = seen.scanned {
        if tip < scanned {
            return Err(StepError::TipBelow { tip, scanned });
        }
        if round.at_tip && !params.tip_fits_the_scan(scanned, tip) {
            return Err(StepError::TipAbove { tip, scanned });
        }
    }
    let (scanned, before) = heights(db.conn())?;
    let now_ms = round.now_ms;
    // Both heights are empty, or lower, after the wallet was taken back or made again.
    let written = db.write(|tx| {
        store_list(tx, &seen.listed)?;
        let below = lowest_not_applied(tx)?.map(|height| height.saturating_sub(1));
        let decided = lower(before.min(seen.scanned), below);
        store_heights(tx, params, seen.scanned, decided, tip, now_ms)?;
        // A call before this one compared its places with the list from before. Its reading is an old one.
        Ok::<_, StepError>((decided, invoice::next_reading(tx)?))
    });
    let (decided, since) = written.map_err(|error| error.at(Item::Heights(tip)))?;
    let mut step = Step {
        since,
        db,
        params,
        source,
        seen,
        round,
        fresh: HashSet::new(),
        asked_about_one: false,
        outcome: Outcome {
            scanned: seen.scanned,
            decided,
            tip,
            ..Outcome::default()
        },
    };
    step.detections(scanned).await?;
    step.decide()?;
    step.refresh_all(before).await?;
    // The last thing here that can fail: when it is written, this step returns what it wrote.
    let paid = step.db.write(|tx| report_refused(tx, now_ms));
    let paid = paid.map_err(|error| StepError::from(error).at(Item::Refused))?;
    step.outcome.reported += paid.len();
    step.outcome.refused_paid = paid;
    Ok(step.outcome)
}

/// The refused invoices that have a payment and were not reported with the reason `?1`, each with its first
/// payment. A restore can refuse as many invoices as there ever were, and anybody can add rows to `reported`:
/// it is read once, and not again for each invoice.
fn refused_and_paid() -> String {
    format!(
        "SELECT i.id, i.merchant_id, i.state, i.amount_zat, p.txid, p.value_zat, p.mined_height \
        FROM invoice i JOIN payment p ON p.id = \
            (SELECT min(id) FROM payment WHERE invoice_id = i.id AND {IS_FOUND}) \
        WHERE NOT (i.{NOT_REFUSED}) AND i.id NOT IN \
            (SELECT invoice_id FROM reported WHERE reason = ?1 AND invoice_id IS NOT NULL) \
        ORDER BY i.id"
    )
}

/// Reports each refused invoice that has a payment now and was not reported before, wherever the payment
/// came from: a step, a call, or the backup.
fn report_refused(tx: &Transaction<'_>, now_ms: i64) -> Result<Vec<RefusedPaid>, DbError> {
    let reason = ReportReason::RefusedInvoice;
    let mut statement = tx.prepare(&refused_and_paid())?;
    let mut rows = statement.query([reason.name()])?;
    let mut paid = Vec::new();
    while let Some(row) = rows.next()? {
        let state: String = row.get("state")?;
        let id = row.get("id")?;
        let found = RefusedPaid {
            row: id,
            merchant_row: row.get("merchant_id")?,
            state: State::from_name(&state).ok_or(DbError::Corrupt("state"))?,
            amount_zat: row.get("amount_zat")?,
            found_zat: found_zat(tx, id)?,
        };
        let report = Row {
            txid: row.get("txid")?,
            pool: WHOLE,
            value_zat: Some(row.get("value_zat")?),
            mined_height: row.get("mined_height")?,
            reason,
        };
        report.store(tx, Some(id), now_ms)?;
        paid.push(found);
    }
    Ok(paid)
}

struct Step<'a, S> {
    /// Every reading of this step has a higher number.
    since: ReadingNumber,
    db: &'a mut Db,
    params: &'a ChainParams,
    source: &'a S,
    seen: &'a Seen,
    round: Round,
    /// The payments this step has read and stored already: the row id of the invoice, and the
    /// transaction. One transaction can pay an invoice whose account the wallet does not have.
    fresh: HashSet<(i64, [u8; TXID_BYTES])>,
    /// Whether the known payments of an invoice were asked for.
    asked_about_one: bool,
    outcome: Outcome,
}

/// Why something was not applied: the step goes on after `Left`, and ends after `Step`.
enum Failure {
    Left(Why),
    Step(StepError),
}

impl From<Why> for Failure {
    fn from(why: Why) -> Self {
        Self::Left(why)
    }
}

impl From<ReadError> for Failure {
    fn from(error: ReadError) -> Self {
        Self::Left(error.into())
    }
}

impl From<DbError> for Failure {
    fn from(error: DbError) -> Self {
        Self::Step(error.into())
    }
}

impl From<rusqlite::Error> for Failure {
    fn from(error: rusqlite::Error) -> Self {
        Self::Step(error.into())
    }
}

impl From<ApplyError> for Failure {
    fn from(error: ApplyError) -> Self {
        match error {
            ApplyError::Check(error) => Self::Left(Why::Check(error)),
            ApplyError::Db(error) => error.into(),
            // The row was read in this step, and no invoice is ever deleted.
            ApplyError::NoInvoice => DbError::Corrupt("invoice").into(),
        }
    }
}

impl<S: ChainSource + Sync> Step<'_, S> {
    /// `before` is the scanned height of the step before.
    async fn detections(&mut self, before: Option<u32>) -> Result<(), StepError> {
        let (mut first, mut over) = (true, false);
        for item in &in_turn(self.db.conn())? {
            let at = |error: StepError| error.at(Item::Listed(item.height));
            let done = if over {
                // No number is taken for the ones that wait, however many there are.
                Err(Why::NotAsked.into())
            } else {
                self.detection(item).await
            };
            let asked = match &done {
                Err(Failure::Left(Why::NotAsked)) => false,
                // It had less time than one question may take, so it is the first of the next step and has
                // all of it. One that was the first already goes on, or it would keep out the others.
                Err(Failure::Left(Why::OutOfTime)) => first,
                _ => true,
            };
            over = matches!(&done, Err(Failure::Left(Why::NotAsked | Why::OutOfTime)));
            first = false;
            if asked {
                // Also when the step ends here: the next one then begins with another transaction.
                let used = self.db.write(|tx| used_its_turn(tx, &item.txid));
                used.map_err(|error| at(error.into()))?;
            }
            match done {
                Ok(()) => self.outcome.applied += 1,
                Err(Failure::Step(error)) => return Err(at(error)),
                Err(Failure::Left(why)) => {
                    // An answer that is late once is no news. One that was missing in the step
                    // before too is.
                    let again = before.is_some_and(|before| item.height <= before);
                    self.leave(item.txid, Some(item.height), None, again, why)
                        .map_err(at)?;
                }
            }
        }
        Ok(())
    }

    /// Reads one transaction of the wallet's list and applies it.
    async fn detection(&mut self, item: &Detected) -> Result<(), Failure> {
        let number = invoice::begin_reading(self.db)?;
        let asked = self.source.transaction(&item.txid);
        let found = self.round.ask(self.round.listed_until, asked).await?;
        let found = found.map_err(ReadError::from)?;
        if !agrees(
            self.db.conn(),
            &item.txid,
            invoice::place_in(found.as_ref()),
        )? {
            return Err(Why::OtherPlace.into());
        }
        let mut readings = Vec::new();
        let mut elsewhere = 0;
        for (account, Account { key, .. }) in &self.seen.accounts.0 {
            let tip = self.outcome.tip;
            let read = invoice::reading_of(key, &item.txid, found.as_ref(), number, tip);
            let (reading, others) = read.map_err(ReadError::from)?;
            elsewhere += others;
            readings.push((*account, reading));
        }
        self.store(item, &readings, elsewhere)
    }

    /// Applies one transaction to every invoice it pays, in one transaction of the database with the
    /// mark that it was handled.
    fn store(
        &mut self,
        item: &Detected,
        readings: &[(u32, Reading)],
        elsewhere: usize,
    ) -> Result<(), Failure> {
        let (params, now_ms, since) = (self.params, self.round.now_ms, self.since);
        let (accounts, every_account) = (&self.seen.accounts, self.seen.every_account);
        let (added, stored) = self.db.write(|tx| {
            let (mut added, mut stored) = (0, Vec::new());
            if elsewhere > 0 {
                let row = Row::of_other_pool(item);
                added += row.store(tx, None, now_ms)?;
            }
            for (account, reading) in readings {
                let mut paid = BTreeSet::new();
                for output in reading.outputs.iter().filter(|o| o.value_zat > 0) {
                    let nonce = memo::nonce_of(&output.memo[..]);
                    let payee = nonce.map(|nonce| payee(tx, nonce)).transpose()?.flatten();
                    let (reason, id) = match (nonce, payee) {
                        (Some(nonce), Some(payee)) if payee.account == *account => {
                            paid.insert((nonce, payee));
                            continue;
                        }
                        // The invoice is read with the key of its own merchant's account only.
                        (_, Some(payee)) => (ReportReason::OtherReceiver, Some(payee.id)),
                        (_, None) => (ReportReason::NoInvoice, None),
                    };
                    let report = Report {
                        txid: reading.txid,
                        action: Some(output.action),
                        value_zat: output.value_zat,
                        mined_height: mined_height(reading.place),
                        reason,
                    };
                    added += Row::of(&report).store(tx, id, now_ms)?;
                }
                for (nonce, payee) in paid {
                    let covered = accounts.cover(payee.account, payee.issued_height);
                    let reading = std::slice::from_ref(reading);
                    let applied = invoice::apply(tx, params, nonce, covered, since, reading)?;
                    added += store_reports(tx, &applied, payee.id, now_ms)?;
                    stored.push((payee.id, item.txid));
                }
            }
            tx.execute(
                "INSERT INTO detection (txid, height, every_account) VALUES (?1, ?2, ?3) \
                ON CONFLICT (txid) DO UPDATE SET height = excluded.height, \
                every_account = excluded.every_account",
                params![item.txid, item.height, every_account],
            )?;
            Ok::<_, Failure>((added, stored))
        })?;
        self.fresh.extend(stored);
        self.outcome.reported += added;
        Ok(())
    }

    /// Keeps what was not applied for the caller, and tells the operator when `again` or when it is
    /// more than a missing answer. `invoice` is the one whose stored payment it is.
    fn leave(
        &mut self,
        txid: [u8; TXID_BYTES],
        listed: Option<u32>,
        invoice: Option<i64>,
        again: bool,
        why: Why,
    ) -> Result<(), StepError> {
        let reason = match &why {
            Why::Read(ReadError::Bytes(_)) => Some(ReportReason::OtherBytes),
            Why::Check(CheckError::OtherAmount { .. }) => Some(ReportReason::OtherAmount),
            Why::Check(CheckError::Sum(_)) => Some(ReportReason::Sum),
            // Without a scanned height no place is another one.
            Why::OtherPlace => {
                (again && self.outcome.scanned.is_some()).then_some(ReportReason::OtherPlace)
            }
            // Nothing was found out about it in this part of the step.
            Why::NotAsked if listed.is_some() => None,
            Why::Read(_) | Why::NotAsked | Why::OutOfTime => again.then_some(ReportReason::NotRead),
        };
        if let Some(reason) = reason {
            let row = Row {
                txid,
                pool: WHOLE,
                value_zat: None,
                mined_height: listed,
                reason,
            };
            let now_ms = self.round.now_ms;
            let store = |tx: &Transaction<'_>| row.store(tx, invoice, now_ms);
            self.outcome.reported += self.db.write(store)?;
        }
        self.outcome.left.push(Left { txid, listed, why });
        Ok(())
    }

    /// Writes the scanned height, or the block below the lowest transaction that this step left when that is
    /// lower. The others were applied for the accounts that the wallet has.
    fn decide(&mut self) -> Result<(), StepError> {
        let left = self.outcome.left.iter().filter_map(|left| left.listed);
        // Every block below the lowest transaction that is left was applied.
        let below = left.min().map(|height| height.saturating_sub(1));
        let (scanned, tip) = (self.outcome.scanned, self.outcome.tip);
        let decided = lower(scanned, below);
        let (params, now_ms) = (self.params, self.round.now_ms);
        let written = self
            .db
            .write(|tx| store_heights(tx, params, scanned, decided, tip, now_ms));
        written.map_err(|error| error.at(Item::Heights(tip)))?;
        self.outcome.decided = decided;
        Ok(())
    }

    /// `before` is the decided height of the step before. An invoice that was still watched there is
    /// read once more, however far the scan went in between. The new height is written already, so when
    /// the step stops here no later one makes that last reading.
    async fn refresh_all(&mut self, before: Option<u32>) -> Result<(), StepError> {
        // Without a height every invoice that can be watched is, and `None` is below every height.
        let decided = before.min(self.outcome.decided);
        for invoice in watched(self.db, self.params, decided, Some(self.since))? {
            let done = self.refresh(&invoice).await;
            done.map_err(|error| error.at(Item::Invoice(invoice.id)))?;
        }
        Ok(())
    }

    /// Reads the payments of one invoice again and applies them together. When one of them cannot be
    /// read the others only take a CONFIRMED invoice back: the depth of a payment is not counted on
    /// from an old answer. After its lifetime an open invoice can be closed or go to a review all the same,
    /// when each payment that is not read was missed twice and its merchant's account is covered.
    async fn refresh(&mut self, invoice: &Watched) -> Result<(), StepError> {
        let covered = self
            .seen
            .accounts
            .cover(invoice.account, invoice.issued_height);
        if !covered {
            self.outcome.not_covered.push(invoice.id);
        }
        let (params, now_ms, since) = (self.params, self.round.now_ms, self.since);
        let (nonce, id) = (&invoice.nonce, invoice.id);
        let (mut readings, mut unread) = (Vec::new(), Vec::new());
        let (mut asked, mut cut, mut ended) = (false, false, None);
        for txid in &invoice.payments {
            if self.fresh.contains(&(id, *txid)) {
                continue;
            }
            let done = self.read_again(invoice.account, txid).await;
            asked |= !matches!(done, Err(Failure::Left(Why::NotAsked)));
            match done {
                Ok(reading) => readings.push(reading),
                Err(Failure::Step(error)) => {
                    ended = Some(error);
                    break;
                }
                Err(Failure::Left(why)) => {
                    cut |= matches!(why, Why::NotAsked | Why::OutOfTime);
                    unread.push((*txid, why));
                }
            }
        }
        // One that the end of the time cut short is the first of the next step and has all of it. One that
        // was the first already goes on, or it would keep out the others.
        let turn = asked && (!cut || !self.asked_about_one || ended.is_some());
        self.asked_about_one |= asked;
        if turn {
            // Also when the step ends here: the next one then begins with another invoice.
            self.db.write(|tx| invoice::used_its_turn(tx, id))?;
        }
        if let Some(error) = ended {
            return Err(error);
        }
        // Counted together with what the answers bring, and only when the invoice had its turn: one that
        // waits for it was not missed.
        let miss = |tx: &Transaction<'_>, txids: Vec<[u8; TXID_BYTES]>| {
            let counted = txids.into_iter().filter(|_| turn);
            let counted = counted.map(|txid| Ok((txid, invoice::miss(tx, id, &txid, since)?)));
            counted.collect::<Result<HashMap<_, _>, DbError>>()
        };
        let applied = self.db.write(|tx| {
            let asked = readings.len() + unread.len();
            let every = invoice::every_payment_is_read(tx, id, since, asked, &readings)?;
            let missed = miss(tx, unread.iter().map(|(txid, _)| *txid).collect())?;
            let applied = if every {
                invoice::apply(tx, params, nonce, covered, since, &readings)?
            } else {
                invoice::step_back_or_close(tx, params, nonce, covered, since, &readings)?
            };
            Ok::<_, Failure>((store_reports(tx, &applied, id, now_ms)?, missed))
        });
        let missed = match applied {
            Ok((added, missed)) => {
                self.outcome.reported += added;
                missed
            }
            Err(Failure::Step(error)) => return Err(error),
            Err(Failure::Left(why)) => {
                // None of the readings is stored, so they do not count.
                let back = self.db.write(|tx| {
                    let missed = miss(tx, invoice.payments.clone())?;
                    invoice::step_back_or_close(tx, params, nonce, covered, since, &[])?;
                    Ok::<_, Failure>(missed)
                });
                let named = match why {
                    Why::Check(CheckError::OtherAmount { txid }) => txid,
                    // A sum is of all of them.
                    _ => invoice.payments.first().copied().unwrap_or_default(),
                };
                unread.push((named, why));
                match back {
                    Ok(missed) => missed,
                    Err(Failure::Step(error)) => return Err(error),
                    // What is stored is refused too.
                    Err(Failure::Left(_)) => HashMap::new(),
                }
            }
        };
        // One that no later step reads again has to be told now.
        let decided = self.outcome.decided;
        let last = !invoice.state.is_watched(params, &invoice.heights, decided);
        for (txid, why) in unread {
            let twice = missed.get(&txid).is_some_and(|steps| *steps > 1);
            // A place that differs is news the first time.
            let again = last || twice || matches!(why, Why::OtherPlace);
            self.leave(txid, None, Some(id), again, why)?;
        }
        Ok(())
    }

    async fn read_again(
        &mut self,
        account: u32,
        txid: &[u8; TXID_BYTES],
    ) -> Result<Reading, Failure> {
        let number = invoice::begin_reading(self.db)?;
        let (accounts, tip) = (&self.seen.accounts, self.outcome.tip);
        let asked = invoice::read_transaction(self.source, accounts, account, txid, number, tip);
        let reading = self.round.ask(self.round.until, asked).await??;
        if !agrees(self.db.conn(), txid, reading.place)? {
            return Err(Why::OtherPlace.into());
        }
        Ok(reading)
    }
}

/// Whether the wallet can be right when the transaction is in this place. One that it lists is in the
/// block it was found in and nowhere else. One that it does not list is in no block it scanned. While
/// it has no scanned height it agrees with no block, also not for one that it lists.
///
/// The list and the scanned height are those of the last step, stored together. So this says the same
/// to a step and to a call, whatever the watcher could read of the transaction.
pub(crate) fn agrees(
    conn: &Connection,
    txid: &[u8; TXID_BYTES],
    place: Place,
) -> Result<bool, DbError> {
    let (scanned, _) = heights(conn)?;
    let sql = "SELECT height FROM listed WHERE txid = ?1";
    let listed: Option<u32> = conn.query_row(sql, [txid], |row| row.get(0)).optional()?;
    Ok(match (scanned, listed, place) {
        (None, _, Place::Mined(_)) => false,
        (_, Some(height), place) => place == Place::Mined(height),
        (Some(scanned), None, Place::Mined(height)) => height > scanned,
        (_, None, _) => true,
    })
}

/// Applies what was read again of the stored payments of an invoice. `agreed` holds the readings that the
/// wallet [`agrees`] with: any other is no answer. Unless they are of [every](invoice::every_payment_is_read)
/// payment, or with one that cannot be true, the one move is from CONFIRMED back to SEEN. It closes no
/// invoice: only a step does.
pub(crate) fn apply_known(
    tx: &Transaction<'_>,
    params: &ChainParams,
    nonce: &str,
    covered: bool,
    since: ReadingNumber,
    every: bool,
    agreed: &[Reading],
) -> Result<Applied, ApplyError> {
    let applied = if every {
        invoice::apply_open(tx, params, nonce, covered, since, agreed)
    } else {
        invoice::step_back(tx, params, nonce, since, agreed)
    };
    match applied {
        Err(ApplyError::Check(_)) => invoice::step_back(tx, params, nonce, since, &[]),
        applied => applied,
    }
}

impl WalletAccounts {
    /// Whether the wallet scans `account` from the height of issue `issued` on.
    fn cover(&self, account: u32, issued: u32) -> bool {
        let birthday = self.0.get(&account).and_then(|account| account.birthday);
        covers(birthday, issued)
    }
}

impl Round {
    /// The answer, or why there is none: the time of the part of the step that ends at `part`, or that of
    /// one question, was over. With [`Why::NotAsked`] there was no time left to ask.
    async fn ask<T>(&self, part: Instant, asked: impl Future<Output = T>) -> Result<T, Why> {
        let (now, until) = (Instant::now(), part.min(self.until));
        if now >= until {
            return Err(Why::NotAsked);
        }
        let end = until.min(now + self.question);
        let answer = timeout_at(end, asked).await;
        answer.map_err(|_| {
            if end < until {
                ReadError::Source(SourceError::Deadline).into()
            } else {
                Why::OutOfTime
            }
        })
    }
}

/// A row of `reported`.
struct Row {
    txid: [u8; TXID_BYTES],
    /// The pool and the position of the output.
    pool: (&'static str, i64),
    /// The row has no amount for one that is over [`MAX_STORED`].
    value_zat: Option<u64>,
    mined_height: Option<u32>,
    reason: ReportReason,
}

impl Row {
    fn of(report: &Report) -> Self {
        Self {
            txid: report.txid,
            pool: report
                .action
                .map_or(WHOLE, |action| (PAYMENT_POOL, i64::from(action))),
            value_zat: Some(report.value_zat),
            mined_height: report.mined_height,
            reason: report.reason,
        }
    }

    /// One row for all outputs of the transaction in other pools: only their number is known.
    fn of_other_pool(item: &Detected) -> Self {
        Self {
            txid: item.txid,
            pool: (OTHER_POOL, 0),
            value_zat: None,
            mined_height: Some(item.height),
            reason: ReportReason::OtherPool,
        }
    }

    /// Stores the row unless the same thing was reported before. The amount above an invoice's own can
    /// change when another payment is mined, so that one is brought up to date. Gives the number of rows
    /// added or changed.
    fn store(
        &self,
        tx: &Transaction<'_>,
        invoice: Option<i64>,
        now_ms: i64,
    ) -> Result<usize, DbError> {
        Ok(tx.execute(
            "INSERT INTO reported (txid, pool, action, value_zat, mined_height, reason, \
            invoice_id, at_ms) VALUES (:txid, :pool, :action, :value_zat, :mined_height, :reason, \
            :invoice_id, :at_ms) \
            ON CONFLICT (txid, pool, action, reason, ifnull(invoice_id, 0)) DO UPDATE \
            SET value_zat = excluded.value_zat, mined_height = excluded.mined_height, \
            at_ms = excluded.at_ms \
            WHERE reason = :surplus AND value_zat IS NOT excluded.value_zat",
            named_params! {
                ":txid": self.txid,
                ":pool": self.pool.0,
                ":action": self.pool.1,
                ":value_zat": self.value_zat.filter(|value| *value <= MAX_STORED),
                ":mined_height": self.mined_height,
                ":reason": self.reason.name(),
                ":invoice_id": invoice,
                ":at_ms": now_ms,
                ":surplus": ReportReason::Surplus.name(),
            },
        )?)
    }
}

/// Stores what the operator is to be told of an invoice, each thing once. Gives the number of rows
/// added or changed.
pub(crate) fn store_reports(
    tx: &Transaction<'_>,
    applied: &Applied,
    invoice: i64,
    now_ms: i64,
) -> Result<usize, DbError> {
    let mut added = 0;
    for report in &applied.reports {
        added += Row::of(report).store(tx, Some(invoice), now_ms)?;
    }
    Ok(added)
}

/// The invoice that a memo names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Payee {
    id: i64,
    account: u32,
    issued_height: u32,
}

fn payee(tx: &Transaction<'_>, nonce: &str) -> Result<Option<Payee>, DbError> {
    let sql = "SELECT i.id, m.account, i.issued_height \
        FROM invoice i JOIN merchant m ON m.id = i.merchant_id WHERE i.nonce = ?1";
    let payee = tx.query_row(sql, [nonce], |row| {
        Ok(Payee {
            id: row.get(0)?,
            account: row.get(1)?,
            issued_height: row.get(2)?,
        })
    });
    Ok(payee.optional()?)
}

/// `scanned_height` and `decided_height` as they are stored.
pub(crate) fn heights(conn: &Connection) -> Result<(Option<u32>, Option<u32>), DbError> {
    let sql = "SELECT scanned_height, decided_height FROM scan";
    let row = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
    Ok(conn.query_row(sql, [], row)?)
}

/// Whether the transaction of a row of `listed` was applied: in the block where the list has it, and
/// with the account of every merchant. One that was applied without an account stays among those to
/// ask for, since the wallet can have that account now.
const APPLIED: &str = "EXISTS (SELECT 1 FROM detection WHERE detection.txid = listed.txid \
    AND detection.height = listed.height AND detection.every_account = 1)";

/// The transactions of the stored list that are not applied, in the order of their turns.
fn in_turn(conn: &Connection) -> Result<Vec<Detected>, DbError> {
    let sql =
        format!("SELECT txid, height FROM listed WHERE NOT {APPLIED} ORDER BY tried, height, txid");
    let mut statement = conn.prepare(&sql)?;
    let rows = statement.query_map([], |row| {
        Ok(Detected {
            txid: row.get(0)?,
            height: row.get(1)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Puts a transaction behind all the others on the list.
fn used_its_turn(tx: &Transaction<'_>, txid: &[u8; TXID_BYTES]) -> Result<(), DbError> {
    let number = invoice::next_reading(tx)?;
    let sql = "UPDATE listed SET tried = ?1 WHERE txid = ?2";
    tx.execute(sql, params![number.0, txid])?;
    Ok(())
}

/// Puts the wallet's list in the place of the one before, and removes the mark of each transaction
/// that is not on it at the marked height. One that stays on the list keeps its turn, and a new one
/// comes behind all that were there before.
fn store_list(tx: &Transaction<'_>, listed: &[Detected]) -> Result<(), DbError> {
    let turns: HashMap<[u8; TXID_BYTES], i64> = {
        let mut statement = tx.prepare("SELECT txid, tried FROM listed")?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };
    // Above every turn of the list, also when the last number was one.
    let sql = "SELECT last_reading + 1 FROM scan";
    let behind: i64 = tx.query_row(sql, [], |row| row.get(0))?;
    tx.execute("DELETE FROM listed", [])?;
    let sql = "INSERT OR REPLACE INTO listed (txid, height, tried) VALUES (?1, ?2, ?3)";
    let mut insert = tx.prepare(sql)?;
    for item in listed {
        let tried = turns.get(&item.txid).unwrap_or(&behind);
        insert.execute(params![item.txid, item.height, tried])?;
    }
    let sql = "DELETE FROM detection WHERE NOT EXISTS (SELECT 1 FROM listed \
        WHERE listed.txid = detection.txid AND listed.height = detection.height)";
    tx.execute(sql, [])?;
    Ok(())
}

/// The height of the lowest transaction on the stored list that was not applied.
fn lowest_not_applied(tx: &Transaction<'_>) -> Result<Option<u32>, DbError> {
    let sql = format!("SELECT min(height) FROM listed WHERE NOT {APPLIED}");
    Ok(tx.query_row(&sql, [], |row| row.get(0))?)
}

/// `scanned`, or `below` when it is lower. `None` for `below` is no bound.
fn lower(scanned: Option<u32>, below: Option<u32>) -> Option<u32> {
    scanned.map(|scanned| below.map_or(scanned, |below| below.min(scanned)))
}

/// Writes how far the chain was read, and takes back what is not deep at these heights.
fn store_heights(
    tx: &Transaction<'_>,
    params: &ChainParams,
    scanned: Option<u32>,
    decided: Option<u32>,
    tip: u32,
    now_ms: i64,
) -> Result<(), StepError> {
    tx.execute(
        "UPDATE scan SET scanned_height = ?1, decided_height = ?2, tip = ?3, tip_read_at_ms = ?4",
        params![scanned, decided, tip, now_ms],
    )?;
    invoice::step_back_all(tx, params)?;
    Ok(())
}

fn merchant_accounts(db: &Db) -> Result<Vec<u32>, DbError> {
    let mut statement = db
        .conn()
        .prepare("SELECT DISTINCT account FROM merchant ORDER BY account")?;
    let accounts = statement.query_map([], |row| row.get(0))?;
    Ok(accounts.collect::<Result<_, _>>()?)
}

struct Watched {
    id: i64,
    nonce: String,
    state: State,
    heights: InvoiceHeights,
    issued_height: u32,
    account: u32,
    payments: Vec<[u8; TXID_BYTES]>,
}

/// The invoices whose payments are still read, in the order of their turns. Those without a payment come
/// first: nothing is asked about them.
///
/// One with a payment that was read after `since` is there whatever its heights say, because its
/// other payments have to be read too before it moves.
fn watched(
    db: &Db,
    params: &ChainParams,
    decided: Option<u32>,
    since: Option<ReadingNumber>,
) -> Result<Vec<Watched>, DbError> {
    // The states that can be watched at all. The heights of the row decide after it.
    let never_decided = InvoiceHeights {
        deadline: u32::MAX,
        lifetime: u32::MAX,
    };
    let states = State::ALL.iter();
    let states = states.filter(|state| state.is_watched(params, &never_decided, None));
    let states: Vec<&str> = states.map(|state| state.name()).collect();
    let marks = vec!["?"; states.len()].join(", ");
    let sql = format!(
        "SELECT i.id, i.nonce, i.state, i.issued_height, i.deadline, i.lifetime, m.account, \
        (SELECT max(reading) FROM payment WHERE invoice_id = i.id) AS last_reading \
        FROM invoice i JOIN merchant m ON m.id = i.merchant_id WHERE i.state IN ({marks}) \
        ORDER BY (SELECT ifnull(min(tried), 0) FROM payment WHERE invoice_id = i.id), i.id"
    );
    let mut payments = db
        .conn()
        .prepare("SELECT txid FROM payment WHERE invoice_id = ?1 ORDER BY id")?;
    let mut statement = db.conn().prepare(&sql)?;
    let mut rows = statement.query(params_from_iter(states))?;
    let mut watched = Vec::new();
    while let Some(row) = rows.next()? {
        let state: String = row.get("state")?;
        let state = State::from_name(&state).ok_or(DbError::Corrupt("state"))?;
        let heights = InvoiceHeights {
            deadline: row.get("deadline")?,
            lifetime: row.get("lifetime")?,
        };
        let last: Option<i64> = row.get("last_reading")?;
        let read_now = since.is_some_and(|since| last.is_some_and(|last| last > since.0));
        if !read_now && !state.is_watched(params, &heights, decided) {
            continue;
        }
        let id = row.get("id")?;
        let txids = payments.query_map([id], |row| row.get(0))?;
        watched.push(Watched {
            id,
            nonce: row.get("nonce")?,
            state,
            heights,
            issued_height: row.get("issued_height")?,
            account: row.get("account")?,
            payments: txids.collect::<Result<_, _>>()?,
        });
    }
    Ok(watched)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use pay_core::datadir::DataDir;

    use super::*;

    #[test]
    fn a_report_is_stored_whatever_its_amount_is() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut db = Db::open(&Arc::new(DataDir::open(tmp.path()).unwrap())).unwrap();
        let most = u64::try_from(i64::MAX).unwrap();
        for (action, value_zat) in [(0, most), (1, most + 1), (2, u64::MAX)] {
            let row = Row::of(&Report {
                txid: [7; TXID_BYTES],
                action: Some(action),
                value_zat,
                mined_height: None,
                reason: ReportReason::NoInvoice,
            });
            let added = db.write(|tx| row.store(tx, None, 0));
            assert_eq!(added.map_err(|error| error.to_string()), Ok(1));
        }
        let sql = "SELECT value_zat FROM reported ORDER BY action";
        let mut statement = db.conn().prepare(sql).unwrap();
        let stored = statement.query_map([], |row| row.get(0)).unwrap();
        let stored: Vec<Option<u64>> = stored.map(Result::unwrap).collect();
        assert_eq!(stored, [Some(most), None, None]);
    }

    /// With a read of `reported` for each invoice, a step of a large database holds up the calls and the payouts.
    #[test]
    fn the_reports_are_not_read_again_for_each_refused_invoice() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let db = Db::open(&Arc::new(DataDir::open(tmp.path()).unwrap())).unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {}", refused_and_paid());
        let mut statement = db.conn().prepare(&sql).unwrap();
        let rows = statement.query_map(["x"], |row| {
            Ok((row.get("id")?, row.get("parent")?, row.get("detail")?))
        });
        let plan: Vec<(i64, i64, String)> = rows.unwrap().map(Result::unwrap).collect();
        let of_reports = plan.iter().filter(|(.., what)| what.contains("reported"));
        let around: Vec<&str> = of_reports
            .filter_map(|(_, parent, _)| plan.iter().find(|(id, ..)| id == parent))
            .map(|(.., what)| what.as_str())
            .collect();
        assert_eq!(around.len(), 1, "{plan:?}");
        assert!(!around[0].starts_with("CORRELATED"), "{plan:?}");
    }

    /// Another payment was mined, so more of this one is above the amount. The operator reads one row
    /// with the present amount, and every other report stays as it was first.
    #[test]
    fn a_surplus_that_changed_is_brought_up_to_date() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let mut db = Db::open(&Arc::new(DataDir::open(tmp.path()).unwrap())).unwrap();
        for (reason, second) in [(ReportReason::Surplus, 1), (ReportReason::NoInvoice, 0)] {
            for (value_zat, expected) in [(20, 1), (50, second), (50, 0)] {
                let row = Row::of(&Report {
                    txid: [7; TXID_BYTES],
                    action: None,
                    value_zat,
                    mined_height: Some(5),
                    reason,
                });
                let changed = db.write(|tx| row.store(tx, None, 0));
                assert_eq!(changed.map_err(|error| error.to_string()), Ok(expected));
            }
        }
        let sql = "SELECT value_zat FROM reported ORDER BY id";
        let mut statement = db.conn().prepare(sql).unwrap();
        let stored = statement.query_map([], |row| row.get(0)).unwrap();
        let stored: Vec<u64> = stored.map(Result::unwrap).collect();
        assert_eq!(stored, [50, 20]);
    }
}
