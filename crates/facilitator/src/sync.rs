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

/// How long one run brings the wallet nearer to the tip. With [`STEP_LIMIT`] a turn ends within four
/// minutes, about ten blocks at the block target. The deadline of an invoice leaves the payer a
/// margin of 120.
pub const SYNC_LIMIT: Duration = Duration::from_secs(120);

/// How long one step of the watcher asks the source.
pub const STEP_LIMIT: Duration = Duration::from_secs(120);

/// How long a step waits for one answer of the source, so that one that never comes does not use the
/// time of the others. Twelve such answers still use the whole of [`STEP_LIMIT`].
pub const QUESTION_LIMIT: Duration = Duration::from_secs(10);

/// In how many runs one after the other the wallet has to stop before a new wallet file is the way
/// out. A busy database gives one of the same errors, and another server can give other blocks.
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
    /// Answers without blocks, one after the other.
    unavailable: u32,
    /// How many blocks are still asked for one at a time.
    alone: u32,
    /// Runs in which the wallet stopped, one after the other.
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
    #[error("the wallet stopped, {} so far: {error}{}", in_runs(*.runs), advice(*.runs))]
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
        more => format!("{more} runs in a row"),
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

/// Brings the wallet nearer to the tip, then applies what it found. A wallet that does not go on
/// does not end the turn: the payments that are known are read again all the same, and
/// `decided_height` stays where the wallet is.
pub async fn turn<F: BlockFeed + Send + Sync + 'static>(
    sync: &mut WalletSync<F>,
    db: &mut Db,
    params: &ChainParams,
    now_ms: i64,
) -> Turn {
    let synced = sync.run().await;
    let round = Round {
        now_ms,
        at_tip: synced.trouble.is_none(),
        until: Instant::now() + STEP_LIMIT,
        question: QUESTION_LIMIT,
    };
    let seen = sync.wallet().map(|wallet| look(db, params, wallet));
    let step = match seen {
        None => None,
        Some(Err(error)) => Some(Err(error)),
        Some(Ok(seen)) => Some(step(db, params, &*sync.feed, &seen, round).await),
    };
    Turn { synced, step }
}
