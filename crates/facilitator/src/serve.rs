//! The running service: the watcher, the payout worker and the API of the merchants, in one process.
//!
//! The watcher runs one turn after another. The worker starts with it and follows what it may have sent
//! before, and begins nothing new while the last turn was not good. The API does not listen before the
//! first good turn: until then what is stored can be of a wallet that is behind, or of a chain that has
//! moved on. The system refuses a connection that comes before that, so no call waits that would be carried
//! out after its client gave up. Later the API stays open also after a turn that was not good: what it
//! answers then rests on the tip it was read at.
//!
//! When one of the three ends by itself the other two are stopped, and the service has failed. Nothing is
//! cut off: a stop waits for the turn, the step of the worker and the calls that are under way.
//!
//! While one write of a step fails each time, no turn is good: payouts wait, and after a new start no call
//! is answered, until a person has acted. The log then says at which transaction or invoice it was.

use std::fmt::Write as _;
use std::future::{poll_fn, Future};
use std::io;
use std::net::SocketAddr;
use std::pin::{pin, Pin};
use std::sync::Arc;
use std::task::Poll;
use std::time::Duration;

use pay_core::params::ChainParams;
use pay_core::settlement::Settlement;
use tokio::sync::watch::{self, Receiver, Sender};
use tokio::task::{JoinError, JoinHandle};
use tokio::time::{timeout, Instant};
use zcash_watch::BlockFeed;

use crate::accounts::Opened;
use crate::api::{self, Keys, Server, ServerError, Timing};
use crate::db::{Db, DbError};
use crate::payout::{self, Sources, Worker};
use crate::sync::{turn, Trouble, Turn, WalletSync};
use crate::watch::{StepError, WalletAccounts, Why};

/// The time from the end of a turn to the start of the next one, also after an error. It limits what the
/// source is asked. It is below the time of a block, so that a tip is young enough to issue an invoice at
/// for most of the time.
pub const PAUSE: Duration = Duration::from_secs(20);

/// After this time without a good turn the log has an error, and once more each time it is over again.
const LONG_WITHOUT: Duration = Duration::from_secs(5 * 60);

/// How many rows one line of the log names.
const MOST_NAMED: usize = 10;

/// What the service runs with, beside its files.
pub struct Config<S, C> {
    pub params: ChainParams,
    /// The one adapter of the process: it holds the key that payouts are signed with.
    pub settlement: Arc<S>,
    /// The watcher and the API ask the first one.
    pub sources: Sources<C>,
    pub keys: Keys,
    /// In milliseconds since the Unix epoch.
    pub clock: fn() -> u64,
    pub timing: Timing,
    /// [`PAUSE`], but for tests.
    pub pause: Duration,
}

#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    #[error(transparent)]
    Server(#[from] ServerError),
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("the {0} ended, so the service stopped: {1}")]
    Ended(&'static str, Cause),
}

/// Why a part of the service ended without being stopped.
#[derive(Debug, thiserror::Error)]
pub enum Cause {
    #[error(transparent)]
    Db(#[from] DbError),
    #[error("cannot listen: {0}")]
    Listen(#[from] io::Error),
    #[error("a panic")]
    Panic,
    #[error("no reason was given")]
    Unknown,
}

type Part = (&'static str, JoinHandle<Result<(), Cause>>);

/// The service, with its address, not listening and not running yet.
pub struct Service<S, C> {
    server: Server,
    watcher: Watcher<C>,
    worker: Worker<Arc<S>, C, WalletAccounts>,
    ready: Receiver<bool>,
}

impl<S, C> Service<S, C>
where
    S: Settlement + 'static,
    C: BlockFeed + Clone + Send + Sync + 'static,
{
    /// Takes `address`, which only programs of this machine reach. `opened` is what
    /// [`accounts::open`](crate::accounts::open) gave: there is one service on a data directory.
    pub fn bind(
        opened: Opened,
        address: SocketAddr,
        config: Config<S, C>,
    ) -> Result<Self, ServeError> {
        let Opened {
            dir,
            db,
            wallet,
            accounts,
        } = opened;
        let Config {
            params,
            settlement,
            sources,
            keys,
            clock,
            timing,
            pause,
        } = config;
        let feed = sources.first().clone();
        let of_api = api::Config {
            params,
            settlement: Arc::clone(&settlement),
            chain: feed.clone(),
            wallet: accounts.clone(),
            keys,
            clock: Box::new(clock),
            timing,
        };
        let server = Server::bind(address, Db::open_existing(&dir)?, of_api)?;
        let of_worker = payout::Config {
            params,
            settlement,
            sources,
            wallet: accounts,
            clock: Box::new(clock),
        };
        let (says, ready) = watch::channel(false);
        let of_worker = Arc::new(of_worker);
        let worker = Worker::new(of_worker, Db::open_existing(&dir)?, ready.clone());
        let watcher = Watcher {
            sync: WalletSync::new(dir, wallet, Arc::new(feed)),
            db,
            params,
            clock,
            pause,
            ready: says,
        };
        Ok(Self {
            server,
            watcher,
            worker,
            ready,
        })
    }

    pub fn address(&self) -> std::io::Result<SocketAddr> {
        self.server.address()
    }

    /// Runs until `stop` ends, and then until everything that is under way has ended. Nothing is begun when
    /// it ended already. `answers` is called once, when the API begins to answer. A caller that drops this
    /// future stops nothing.
    pub async fn run(
        self,
        stop: impl Future<Output = ()>,
        answers: impl FnOnce() + Send + 'static,
    ) -> Result<(), ServeError> {
        let Self {
            server,
            watcher,
            worker,
            ready,
        } = self;
        let mut stop = pin!(stop);
        if poll_fn(|cx| Poll::Ready(stop.as_mut().poll(cx).is_ready())).await {
            tracing::info!("the service was stopped before it began");
            return Ok(());
        }
        let (stops, stopped) = watch::channel(false);
        let of_worker = stopped.clone();
        let mut parts: Vec<Part> = vec![
            ("watcher", tokio::spawn(watcher.run(stopped.clone()))),
            (
                "payout worker",
                tokio::spawn(async move {
                    worker.run(of_worker).await;
                    Ok(())
                }),
            ),
            (
                "API",
                tokio::spawn(async move {
                    answer(server, ready, stopped, answers).await?;
                    Ok(())
                }),
            ),
        ];
        let failed = match first_to_end(&mut parts, stop).await {
            None => None,
            Some((name, ended)) => {
                let cause = cause_of(ended).unwrap_or(Cause::Unknown);
                tracing::error!(part = name, %cause, "a part of the service ended, so the others are stopped");
                Some(ServeError::Ended(name, cause))
            }
        };
        stops.send_replace(true);
        tracing::info!("the service stops once what is under way has ended");
        let mut result = failed.map_or(Ok(()), Err);
        for (name, part) in parts {
            if let Some(cause) = cause_of(part.await) {
                tracing::error!(part = name, %cause, "a part of the service did not end well");
                result = result.and(Err(ServeError::Ended(name, cause)));
            }
        }
        result
    }
}

/// The part that ends before `stop` does, which is taken out of `parts`.
async fn first_to_end(
    parts: &mut Vec<Part>,
    mut stop: Pin<&mut impl Future<Output = ()>>,
) -> Option<(&'static str, Result<Result<(), Cause>, JoinError>)> {
    let (at, ended) = poll_fn(|cx| {
        if stop.as_mut().poll(cx).is_ready() {
            return Poll::Ready(None);
        }
        for (at, (_, part)) in parts.iter_mut().enumerate() {
            if let Poll::Ready(ended) = Pin::new(part).poll(cx) {
                return Poll::Ready(Some((at, ended)));
            }
        }
        Poll::Pending
    })
    .await?;
    Some((parts.remove(at).0, ended))
}

/// Why a part failed, or `None` when it ended as it should.
fn cause_of(ended: Result<Result<(), Cause>, JoinError>) -> Option<Cause> {
    match ended {
        Ok(Ok(())) => None,
        Ok(Err(cause)) => Some(cause),
        Err(_) => Some(Cause::Panic),
    }
}

/// Until `stop` holds true, or nobody can set it any more.
async fn stopped(mut stop: Receiver<bool>) {
    let _ = stop.wait_for(|stop| *stop).await;
}

/// Listens after observing a good turn.
async fn answer(
    server: Server,
    mut ready: Receiver<bool>,
    stop: Receiver<bool>,
    answers: impl FnOnce(),
) -> io::Result<()> {
    let good = async {
        // Without a watcher there is no such turn any more, and the stop follows.
        if ready.wait_for(|ready| *ready).await.is_err() {
            std::future::pending::<()>().await;
        }
    };
    let (mut good, mut stopping) = (pin!(good), pin!(stopped(stop.clone())));
    let is_good = poll_fn(|cx| {
        if stopping.as_mut().poll(cx).is_ready() {
            return Poll::Ready(false);
        }
        good.as_mut().poll(cx).map(|()| true)
    });
    if is_good.await {
        let server = server.listen()?;
        tracing::info!("the first good turn is done: calls are answered now");
        answers();
        server.run(stopped(stop)).await;
    }
    Ok(())
}

/// The loop of turns. It alone says whether the last one was good, so when it is gone nobody does.
struct Watcher<C> {
    sync: WalletSync<C>,
    db: Db,
    params: ChainParams,
    clock: fn() -> u64,
    pause: Duration,
    ready: Sender<bool>,
}

impl<C: BlockFeed + Send + Sync + 'static> Watcher<C> {
    /// Turns until `stop` holds true. A turn is never cut off, and a scan that outlived its turn is
    /// waited for at the end. A row that cannot be read ends it: no later turn could read it.
    async fn run(mut self, mut stop: Receiver<bool>) -> Result<(), Cause> {
        let clock = self.clock;
        // A time that the database cannot hold is refused there.
        let clock = move || i64::try_from(clock()).unwrap_or(i64::MAX);
        let mut silence = Silence::since(Instant::now());
        let mut result = Ok(());
        while !*stop.borrow() {
            let done = turn(&mut self.sync, &mut self.db, &self.params, &clock).await;
            let is_good = done.is_good();
            self.ready.send_replace(is_good);
            for line in lines(&done) {
                line.log();
            }
            if let Some(minutes) = silence.after(is_good, Instant::now()) {
                tracing::error!(
                    minutes,
                    "no good turn of the watcher for a while: no payout is begun; the lines before say why"
                );
            }
            if let Some(Err(error)) = done.step {
                if let Some(what) = error.unreadable() {
                    result = Err(DbError::Corrupt(what).into());
                    break;
                }
            }
            if timeout(self.pause, stop.wait_for(|stop| *stop))
                .await
                .is_ok()
            {
                break;
            }
        }
        let finished = self.sync.finish().await;
        result.and(finished.map_err(|_| Cause::Panic))
    }
}

/// How long there was no good turn.
struct Silence {
    last_good: Instant,
    told: Instant,
}

impl Silence {
    fn since(now: Instant) -> Self {
        Self {
            last_good: now,
            told: now,
        }
    }

    /// After a turn: the minutes since the last good one, when the operator is to be told.
    fn after(&mut self, is_good: bool, now: Instant) -> Option<u64> {
        if is_good {
            *self = Self::since(now);
        } else if now.duration_since(self.told) >= LONG_WITHOUT {
            self.told = now;
            return Some(now.duration_since(self.last_good).as_secs() / 60);
        }
        None
    }
}

/// One line for the operator. It names rows, heights and numbers, and no nonce, key, address or
/// transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Line {
    /// Whether a person has to act.
    is_error: bool,
    text: String,
}

impl Line {
    fn log(&self) {
        if self.is_error {
            tracing::error!("{}", self.text);
        } else {
            tracing::warn!("{}", self.text);
        }
    }
}

/// What an operator has to know of a turn. A good one that left nothing has no line.
fn lines(turn: &Turn) -> Vec<Line> {
    let mut lines = Vec::new();
    let mut say = |is_error, text| lines.push(Line { is_error, text });
    let bad = "a turn of the watcher was not good, so no payout is begun before the next good one";
    if let Some(trouble) = &turn.synced.trouble {
        let is_stopped = matches!(trouble, Trouble::Stopped { .. });
        say(is_stopped, format!("{bad}: {trouble}"));
    }
    let done = match &turn.step {
        // The trouble of the wallet says why.
        None => return lines,
        Some(Err(error)) => {
            let is_write = matches!(error, StepError::At { .. });
            let advice = if is_write {
                ". When this comes again for the same one, no turn is good until a person acts: \
                crates/facilitator/README.md, \"Running the service\""
            } else {
                ""
            };
            say(is_write, format!("{bad}: {error}{advice}"));
            return lines;
        }
        Some(Ok(done)) => done,
    };
    if done.scanned.is_none() {
        say(false, format!("{bad}: the wallet has scanned no block"));
    }
    let listed = done.left.iter().filter(|left| left.listed.is_some());
    let (listed, known): (Vec<_>, Vec<_>) = (
        listed.collect(),
        done.left
            .iter()
            .filter(|left| left.listed.is_none())
            .collect(),
    );
    let not_asked = |left: &[&crate::watch::Left]| {
        let had_no_time = left.iter().filter(|left| matches!(left.why, Why::NotAsked));
        had_no_time.count()
    };
    if let Some(lowest) = listed.iter().filter_map(|left| left.listed).min() {
        say(
            false,
            format!(
                "transactions of the wallet that were not applied: {}, of them without time to ask: {}, \
                the lowest in block {lowest}; no invoice expires above that",
                listed.len(),
                not_asked(&listed)
            ),
        );
    }
    if !known.is_empty() {
        say(
            false,
            format!(
                "known payments that were not read again: {}, of them without time to ask: {}",
                known.len(),
                not_asked(&known)
            ),
        );
    }
    if !done.not_covered.is_empty() {
        say(
            true,
            format!(
                "the wallet does not scan these invoices from the block they were issued at, so they do \
                not expire: {}",
                rows(&done.not_covered)
            ),
        );
    }
    for paid in &done.refused_paid {
        say(
            false,
            format!(
                "invoice {} of merchant {}, refused after a restore, has a payment: {}, {} of {} zat \
                found. Its payer may have been served before the restore. What to do depends on the state: \
                crates/facilitator/README.md, \"The refused invoices\"",
                paid.row, paid.merchant_row, paid.state, paid.found_zat, paid.amount_zat
            ),
        );
    }
    if done.reported > 0 {
        say(
            false,
            format!("new rows in the table `reported`: {}", done.reported),
        );
    }
    lines
}

fn rows(all: &[i64]) -> String {
    let mut text = String::new();
    for (at, row) in all.iter().take(MOST_NAMED).enumerate() {
        let comma = if at == 0 { "" } else { ", " };
        // Writing to a `String` does not fail.
        let _ = write!(text, "{comma}{row}");
    }
    if let Some(more) = all.len().checked_sub(MOST_NAMED).filter(|more| *more > 0) {
        let _ = write!(text, " and {more} more");
    }
    text
}

#[cfg(test)]
mod tests {
    use pay_core::invoice::State;
    use pay_core::params::TESTNET;

    use super::*;
    use crate::sync::Synced;
    use crate::watch::{Item, Left, Outcome, RefusedPaid};

    fn turn_with(trouble: Option<Trouble>, step: Option<Result<Outcome, StepError>>) -> Turn {
        let synced = Synced {
            scanned: None,
            rewound_to: Vec::new(),
            trouble,
        };
        Turn { synced, step }
    }

    fn good() -> Outcome {
        Outcome {
            scanned: Some(7),
            ..Outcome::default()
        }
    }

    fn texts(turn: &Turn) -> Vec<(bool, String)> {
        let lines = lines(turn).into_iter();
        lines.map(|line| (line.is_error, line.text)).collect()
    }

    /// An invoice is issued only at a tip that was read a short while ago.
    #[test]
    fn the_pause_is_shorter_than_a_block() {
        assert!(PAUSE < Duration::from_secs(TESTNET.zcash.block_target_secs.into()));
    }

    #[test]
    fn a_good_turn_that_left_nothing_has_no_line() {
        assert!(texts(&turn_with(None, Some(Ok(good())))).is_empty());
    }

    #[test]
    fn every_turn_that_was_not_good_has_a_line_with_its_cause() {
        let bad = [
            (
                turn_with(Some(Trouble::OutOfTime), None),
                "the time of the run",
            ),
            (
                turn_with(Some(Trouble::OutOfTime), Some(Ok(good()))),
                "the time of the run",
            ),
            (
                turn_with(None, Some(Err(StepError::OutOfTime))),
                "did not give the chain tip in time",
            ),
            (
                turn_with(None, Some(Ok(Outcome::default()))),
                "has scanned no block",
            ),
        ];
        for (turn, cause) in bad {
            assert!(!turn.is_good());
            let lines = texts(&turn);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert!(lines[0].1.contains(cause), "{lines:?}");
            assert!(!lines[0].0);
        }
    }

    /// While one write fails each time, no payout is begun: a person has to know where it is.
    #[test]
    fn a_write_that_failed_is_an_error_that_says_where() {
        for (item, named) in [
            (Item::Listed(4_200_007), "block 4200007"),
            (Item::Invoice(12), "invoice 12"),
            (Item::Refused, "the refused invoices"),
        ] {
            let error = DbError::Corrupt("review");
            let lines = texts(&turn_with(None, Some(Err(StepError::At { item, error }))));
            assert_eq!(lines.len(), 1);
            assert!(lines[0].0);
            for part in [named, "until a person acts", "Running the service"] {
                assert!(lines[0].1.contains(part), "{lines:?}");
            }
        }
    }

    /// The service ends for the first kind only: a later turn can write again, and cannot read such a row.
    #[test]
    fn only_a_row_that_cannot_be_read_ends_the_service() {
        let at = |error| StepError::At {
            item: Item::Invoice(12),
            error,
        };
        let failed = || DbError::from(rusqlite::Error::InvalidQuery);
        for (error, what) in [
            (StepError::Db(DbError::Corrupt("state")), Some("state")),
            (at(DbError::Corrupt("rate")), Some("rate")),
            (StepError::Db(failed()), None),
            (at(failed()), None),
            (StepError::OutOfTime, None),
        ] {
            assert_eq!(error.unreadable(), what, "{error}");
        }
    }

    #[test]
    fn what_a_good_turn_left_is_counted_and_no_transaction_is_named() {
        let left = |listed, why| Left {
            txid: [0xab; 32],
            listed,
            why,
        };
        let done = Outcome {
            left: vec![
                left(Some(9), Why::NotAsked),
                left(Some(8), Why::OtherPlace),
                left(None, Why::NotAsked),
                left(None, Why::OutOfTime),
                left(None, Why::NotAsked),
            ],
            not_covered: (1..=12).collect(),
            reported: 3,
            ..good()
        };
        let lines = texts(&turn_with(None, Some(Ok(done))));
        let expected = [
            "were not applied: 2, of them without time to ask: 1, the lowest in block 8",
            "were not read again: 3, of them without time to ask: 2",
            "do not expire: 1, 2, 3, 4, 5, 6, 7, 8, 9, 10 and 2 more",
            "`reported`: 3",
        ];
        assert_eq!(lines.len(), expected.len(), "{lines:?}");
        for ((_, line), part) in lines.iter().zip(expected) {
            assert!(line.contains(part), "{line}");
            assert!(!line.contains("abab") && !line.contains("171"), "{line}");
        }
    }

    #[test]
    fn a_refused_invoice_that_is_paid_has_a_line_of_its_own() {
        let paid = |row, state| RefusedPaid {
            row,
            merchant_row: 7,
            state,
            amount_zat: 1_000_000,
            found_zat: 7,
        };
        let done = Outcome {
            refused_paid: vec![paid(3, State::Seen), paid(12, State::Expired)],
            ..good()
        };
        let lines = texts(&turn_with(None, Some(Ok(done))));
        let line = |row, state| {
            let text = format!(
                "invoice {row} of merchant 7, refused after a restore, has a payment: {state}, 7 of \
                1000000 zat found. Its payer may have been served before the restore. What to do depends \
                on the state: crates/facilitator/README.md, \"The refused invoices\""
            );
            (false, text)
        };
        assert_eq!(lines, [line(3, "SEEN"), line(12, "EXPIRED")]);
    }

    #[test]
    fn the_operator_is_told_after_five_minutes_without_a_good_turn_and_again() {
        let begin = Instant::now();
        let mut silence = Silence::since(begin);
        let mut after = |is_good, minutes: u64| {
            silence.after(is_good, begin + Duration::from_secs(60 * minutes))
        };
        let turns = [
            (false, 4, None),
            (false, 5, Some(5)),
            (false, 9, None),
            (false, 10, Some(10)),
            (true, 11, None),
            (false, 15, None),
            (false, 16, Some(5)),
        ];
        for (is_good, minutes, told) in turns {
            assert_eq!(after(is_good, minutes), told, "{minutes}");
        }
    }
}
