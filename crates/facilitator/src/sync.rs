//! Brings the wallet to the tip and runs a step of the watcher after it.
//!
//! The wallet is changed in a task of its own. When that task takes longer than a run may, the run
//! ends and the task goes on: it is never dropped or aborted, and the next run waits for the same one.

use std::sync::Arc;
use std::time::Duration;

use pay_core::datadir::DataDir;
use pay_core::params::ChainParams;
use tokio::task::JoinHandle;
use tokio::time::{timeout_at, Instant};
use zcash_watch::{
    next_size, sync_step, BlockFeed, Progress, SourceError, SyncCause, SyncError, Wallet,
    WalletError, MAX_BLOCKS,
};

use crate::db::Db;
use crate::watch::{look, step, Outcome, Round, StepError};

/// How long one run brings the wallet nearer to the tip. With [`STEP_LIMIT`] a turn waits at most four
/// minutes for the scan and the source, which is under ten blocks of 25 seconds. The deadline of an
/// invoice leaves a margin of 120 blocks. What a turn does with the wallet file and the database
/// between them has no limit.
pub const SYNC_LIMIT: Duration = Duration::from_secs(120);

/// How long one step of the watcher asks the source, for all its questions together.
pub const STEP_LIMIT: Duration = Duration::from_secs(120);

/// How much of [`STEP_LIMIT`], from its start, is for the tip and for the transactions the wallet lists.
/// The rest, and what they do not use, is for the known payments. An invoice may have 32 of them, and they
/// are all read in one step before it moves up, so this is not more than half.
pub const LISTED_LIMIT: Duration = Duration::from_secs(60);

/// How long a step waits for one answer of the source, so that one that never comes does not use the
/// time of the others. About six of them use up one part of a step.
pub const QUESTION_LIMIT: Duration = Duration::from_secs(10);

/// In how many runs the wallet has to stop, with no step of the scan that succeeded between them,
/// before a new wallet file is the way out. A run that ended for another reason does not count and
/// does not start the count again. A busy database gives one of the same errors, and another server
/// can give other blocks.
const STOPS_FOR_A_NEW_FILE: u32 = 3;

type Done = (Option<Wallet>, Result<Progress, SyncError>);

/// The wallet and the source it is scanned from.
pub struct WalletSync<F> {
    dir: Arc<DataDir>,
    feed: Arc<F>,
    /// `None` while `running` has it, and after its thread ended in a panic.
    wallet: Option<Wallet>,
    running: Option<JoinHandle<Done>>,
    size: u32,
    limit: Duration,
    /// Runs that ended without blocks from the source, since the last step of the scan that succeeded.
    unavailable: u32,
    /// How many blocks are still asked for one at a time.
    alone: u32,
    /// Runs in which the wallet stopped, since the last step of the scan that succeeded.
    stops: u32,
}

/// What a run did with the wallet.
#[derive(Debug)]
pub struct Synced {
    /// The last block scanned in this run.
    pub scanned: Option<u32>,
    /// Every height the wallet was taken back to in this run.
    pub rewound_to: Vec<u32>,
    /// Why the wallet is not at the tip, `None` when it is.
    pub trouble: Option<Trouble>,
}

/// Why a run ended below the tip. The operator is shown the text.
#[derive(Debug, thiserror::Error)]
pub enum Trouble {
    #[error("the time of the run was over; the next one goes on")]
    OutOfTime,
    #[error("the scan is still at work; the next run waits for it")]
    StillRunning,
    /// The wallet does not go on by itself: the errors the README of `zcash-watch` lists.
    #[error("the wallet stopped in {}: {error}{}", in_runs(*.runs), advice(*.runs))]
    Stopped { error: SyncError, runs: u32 },
    /// The source does not give this one block, so the wallet stays below it.
    #[error("block {height} cannot be read from this server: {error}")]
    Block { height: u32, error: SyncError },
    /// Any other error. The next run tries again.
    #[error(transparent)]
    Failed(SyncError),
    #[error("the wallet file: {0}")]
    Wallet(#[from] WalletError),
}

fn in_runs(count: u32) -> String {
    match count {
        1 => "1 run".to_owned(),
        more => format!("{more} runs since it last went on"),
    }
}

fn advice(runs: u32) -> &'static str {
    if runs < STOPS_FOR_A_NEW_FILE {
        "; the next run tries again"
    } else {
        "; a new wallet file with the accounts imported again is needed"
    }
}

/// Whether the wallet stays where it is until it is made again.
fn stops(cause: &SyncCause) -> bool {
    match cause {
        SyncCause::DeepReorg { .. } => true,
        SyncCause::Wallet(error) => matches!(
            error,
            WalletError::Rewind(_)
                | WalletError::NoteTree(_)
                | WalletError::FirstState { .. }
                | WalletError::Repeated(_)
                | WalletError::Conflict
                | WalletError::HashDifference(_)
        ),
        SyncCause::Source(_)
        | SyncCause::Blocks(_)
        | SyncCause::Refused(_)
        | SyncCause::TipBelow { .. }
        | SyncCause::Ended => false,
    }
}

impl<F: BlockFeed + Send + Sync + 'static> WalletSync<F> {
    /// `wallet` is the one of `dir`, with its accounts imported.
    pub fn new(dir: Arc<DataDir>, wallet: Wallet, feed: Arc<F>) -> Self {
        Self {
            dir,
            feed,
            wallet: Some(wallet),
            running: None,
            size: MAX_BLOCKS,
            limit: SYNC_LIMIT,
            unavailable: 0,
            alone: 0,
            stops: 0,
        }
    }

    /// The same with another limit for one run.
    pub fn with_limit(self, limit: Duration) -> Self {
        Self { limit, ..self }
    }

    /// The wallet, but not while a scan is still at work.
    pub fn wallet(&self) -> Option<&Wallet> {
        self.wallet.as_ref()
    }

    /// Waits for a scan that is still at work, however long it takes. A program calls it before it ends, so
    /// that the scan is not cut off. What it did is in the wallet file, and the next start reads it there.
    /// The error is [`SyncCause::Ended`], for a panic of the scan, also inside the wallet work. The next start
    /// scans again after any other error, so that is none here.
    pub async fn finish(self) -> Result<(), SyncCause> {
        let Some(running) = self.running else {
            return Ok(());
        };
        match running.await {
            Err(_) => Err(SyncCause::Ended),
            Ok((_, Err(error))) if matches!(error.cause, SyncCause::Ended) => Err(error.cause),
            Ok(_) => Ok(()),
        }
    }

    /// Scans until the wallet is at the tip, an error ends the run, or its time is over.
    pub async fn run(&mut self) -> Synced {
        let until = Instant::now() + self.limit;
        let mut synced = Synced {
            scanned: None,
            rewound_to: Vec::new(),
            trouble: None,
        };
        loop {
            if self.running.is_none() {
                if Instant::now() >= until {
                    synced.trouble = Some(Trouble::OutOfTime);
                    return synced;
                }
                if let Err(error) = self.start() {
                    synced.trouble = Some(error.into());
                    return synced;
                }
            }
            // The handle stays in `self`, so it is kept when this future is dropped too.
            let Some(running) = self.running.as_mut() else {
                continue;
            };
            let Ok(ended) = timeout_at(until, running).await else {
                synced.trouble = Some(Trouble::StillRunning);
                return synced;
            };
            self.running = None;
            let (wallet, done) = ended.unwrap_or_else(|_| {
                let cause = SyncCause::Ended;
                let error = SyncError {
                    rewound_to: None,
                    cause,
                };
                (None, Err(error))
            });
            self.wallet = wallet;
            let size = self.size;
            self.size = next_size(size, &done);
            let rewound_to = match &done {
                Ok(progress) => progress.rewound_to,
                Err(error) => error.rewound_to,
            };
            synced.rewound_to.extend(rewound_to);
            match done {
                Ok(progress) => {
                    (self.unavailable, self.stops) = (0, 0);
                    if let Some(blocks) = progress.scanned {
                        synced.scanned = Some(*blocks.end());
                        self.alone = self.alone.saturating_sub(1);
                        if self.alone > 0 {
                            self.size = 1;
                        }
                    }
                    if progress.at_tip {
                        return synced;
                    }
                }
                Err(error) if error.wants_fewer() && size > 1 => {}
                Err(error) => {
                    synced.trouble = Some(self.trouble(error, size));
                    return synced;
                }
            }
        }
    }

    fn start(&mut self) -> Result<(), WalletError> {
        let wallet = match self.wallet.take() {
            Some(wallet) => wallet,
            None => Wallet::open(&self.dir)?,
        };
        let (feed, size) = (Arc::clone(&self.feed), self.size);
        let task = async move { sync_step(wallet, &*feed, size).await };
        self.running = Some(tokio::spawn(task));
        Ok(())
    }

    /// Says what an error of a step of `size` blocks is for the operator.
    fn trouble(&mut self, error: SyncError, size: u32) -> Trouble {
        if stops(&error.cause) {
            self.stops = self.stops.saturating_add(1);
            let runs = self.stops;
            return Trouble::Stopped { error, runs };
        }
        let unavailable = matches!(error.cause, SyncCause::Blocks(SourceError::Unavailable));
        if unavailable {
            self.unavailable = self.unavailable.saturating_add(1);
            // One block in the answer can be the reason. Alone, it is found.
            if self.unavailable > 1 && size > 1 {
                (self.alone, self.size) = (size, 1);
            }
        }
        if size == 1 && (unavailable || error.wants_fewer()) {
            if let Some(base) = self.wallet.as_ref().and_then(|wallet| wallet.base().ok()) {
                let height = base.saturating_add(1);
                return Trouble::Block { height, error };
            }
        }
        Trouble::Failed(error)
    }
}

/// What a turn did, for the operator.
#[derive(Debug)]
pub struct Turn {
    pub synced: Synced,
    /// `None` when the wallet was not at hand: nothing was read and no invoice was moved.
    pub step: Option<Result<Outcome, StepError>>,
}

impl Turn {
    /// Whether what is stored is of the wallet that is there now, read up to the tip: the wallet was at the
    /// tip that the scan observed, it has scanned a block, and the step ended without an error. The one
    /// place that says so.
    pub fn is_good(&self) -> bool {
        let has_scanned =
            |step: &Result<Outcome, StepError>| matches!(step, Ok(done) if done.scanned.is_some());
        self.synced.trouble.is_none() && self.step.as_ref().is_some_and(has_scanned)
    }
}

/// Brings the wallet nearer to the tip, then applies what it found. A wallet that does not go on
/// does not end the turn: the payments that are known are read again all the same, and
/// `decided_height` stays where the wallet is.
///
/// `clock` gives milliseconds since the Unix epoch. It is read after the scan, just before the step asks
/// for the tip: an invoice is issued only at a tip that was read a short while ago.
pub async fn turn<F: BlockFeed + Send + Sync + 'static>(
    sync: &mut WalletSync<F>,
    db: &mut Db,
    params: &ChainParams,
    clock: &(dyn Fn() -> i64 + Sync),
) -> Turn {
    let synced = sync.run().await;
    let at_tip = synced.trouble.is_none();
    let seen = sync.wallet().map(|wallet| look(db, wallet));
    let step = match seen {
        None => None,
        Some(Err(error)) => Some(Err(error)),
        Some(Ok(seen)) => {
            // What the wallet file took is no time of the step.
            let round = round(clock(), at_tip, Instant::now());
            Some(step(db, params, &*sync.feed, &seen, round).await)
        }
    };
    Turn { synced, step }
}

/// A step that begins at `begun`, with the limits above.
fn round(now_ms: i64, at_tip: bool, begun: Instant) -> Round {
    Round {
        now_ms,
        at_tip,
        listed_until: begun + LISTED_LIMIT,
        until: begun + STEP_LIMIT,
        question: QUESTION_LIMIT,
    }
}

#[cfg(test)]
mod tests {
    use pay_core::params::TESTNET;

    use super::*;

    /// The numbers the comments of the limits name.
    #[test]
    fn a_turn_waits_for_less_than_the_margin_of_an_invoice() {
        let turn = SYNC_LIMIT + STEP_LIMIT;
        assert_eq!(turn, Duration::from_secs(4 * 60));
        let block = Duration::from_secs(TESTNET.zcash.block_target_secs.into());
        assert_eq!(block, Duration::from_secs(25));
        assert!(turn < 10 * block);
        assert_eq!(TESTNET.invoice.margin_blocks, 120);
    }

    #[test]
    fn each_part_of_a_step_has_time_for_six_questions() {
        let begun = Instant::now();
        let round = round(7, true, begun);
        assert_eq!((round.now_ms, round.at_tip), (7, true));
        assert_eq!(round.question, QUESTION_LIMIT);
        assert_eq!(round.listed_until - begun, 6 * QUESTION_LIMIT);
        assert_eq!(round.until - round.listed_until, 6 * QUESTION_LIMIT);
    }

    #[test]
    fn the_text_says_since_when_the_runs_are_counted() {
        assert_eq!(in_runs(1), "1 run");
        assert_eq!(in_runs(3), "3 runs since it last went on");
    }

    #[test]
    fn a_wallet_that_cannot_go_back_far_enough_has_stopped() {
        assert!(stops(&SyncCause::DeepReorg { scanned: 7 }));
        let (tip, scanned) = (6, 7);
        assert!(!stops(&SyncCause::TipBelow { tip, scanned }));
        assert!(!stops(&SyncCause::Ended));
    }
}
