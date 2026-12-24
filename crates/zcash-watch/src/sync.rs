//! One bounded step of bringing a wallet to the tip of the chain.

use std::ops::RangeInclusive;

use crate::blocks::{
    check, BlockError, BlockFeed, Flaw, Prior, HASH_BYTES, MAX_BLOCKS, MAX_REWIND,
};
use crate::source::SourceError;
use crate::wallet::{Wallet, WalletError};

/// The most hashes of one question of the search for a block the wallet and the server both have.
const SEARCH_BLOCKS: u32 = 25;

/// What a step did. It names heights and nothing of a transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Progress {
    /// The blocks scanned, `None` when there was none to scan.
    pub scanned: Option<RangeInclusive<u32>>,
    /// The height the wallet was taken back to before the scan, when blocks it held were replaced.
    pub rewound_to: Option<u32>,
    /// Whether the last block the wallet scanned is the tip the server gave: the same height, and,
    /// compared in this step, the state of the chain the server gives there or the blocks it sent.
    /// It is the word of that one server. Where nothing was scanned yet there is no block to
    /// compare, only the sizes of the note trees.
    pub at_tip: bool,
}

/// Why a step ended early.
#[derive(Debug, thiserror::Error)]
#[error("{cause}{}", taken_back(*.rewound_to))]
pub struct SyncError {
    /// The height the wallet was taken back to in this step, before it ended.
    pub rewound_to: Option<u32>,
    #[source]
    pub cause: SyncCause,
}

fn taken_back(to: Option<u32>) -> String {
    to.map(|to| format!("; the wallet was taken back to block {to}"))
        .unwrap_or_default()
}

#[derive(Debug, thiserror::Error)]
pub enum SyncCause {
    #[error(transparent)]
    Source(SourceError),
    /// The question for the blocks: one for fewer blocks can be answered.
    #[error("the blocks: {0}")]
    Blocks(SourceError),
    #[error(transparent)]
    Refused(#[from] BlockError),
    #[error(transparent)]
    Wallet(#[from] WalletError),
    /// Another chain, or a server that is behind. The wallet keeps what it holds.
    #[error("the tip of the server is block {tip}, below block {scanned} the wallet scanned")]
    TipBelow { tip: u32, scanned: u32 },
    /// A new wallet file scans the other chain; this one cannot be taken back to it. A wallet that
    /// holds fewer blocks ends here too when all of them were replaced, however few they are.
    #[error("no block of the {MAX_REWIND} below block {scanned} is on the chain of the server")]
    DeepReorg { scanned: u32 },
    /// The thread that had the wallet ended in a panic. The wallet is opened again from its file.
    #[error("the scan ended without an answer")]
    Ended,
}

impl SyncError {
    /// Whether the answer with the blocks was over a limit or late, so that a step with a smaller
    /// size can go further. The questions of the search for a common block do not depend on the size
    /// of the step, and get smaller on their own.
    pub fn wants_fewer(&self) -> bool {
        match &self.cause {
            SyncCause::Blocks(error) => {
                matches!(error, SourceError::TooMuch | SourceError::Deadline)
            }
            SyncCause::Refused(error) => error.flaw == Flaw::Bytes,
            _ => false,
        }
    }
}

/// The size of the next step after one of `size` that ended with `done`: half of it, and at least
/// one block, when the answer was too much; twice as many, and at most [`MAX_BLOCKS`], after a
/// scan; the same otherwise.
pub fn next_size(size: u32, done: &Result<Progress, SyncError>) -> u32 {
    let size = size.clamp(1, MAX_BLOCKS);
    match done {
        Err(error) if error.wants_fewer() => (size / 2).max(1),
        Ok(progress) if progress.scanned.is_some() => (size * 2).min(MAX_BLOCKS),
        _ => size,
    }
}

/// Asks `feed` for the blocks after the last one `wallet` scanned, at most `size` of them (from 1
/// to [`MAX_BLOCKS`]), checks them and scans them.
///
/// At the tip there is no block to ask for, and the state there is compared all the same: a block
/// replaced at the same height is found like any other.
///
/// When the block the wallet goes on from was replaced, the wallet is taken back first, once, to
/// the highest block it has in common with the server, at most [`MAX_REWIND`] below. No other error
/// takes it back.
///
/// One step asks at most 107 questions: the tip, two states, the blocks, and 103 for hashes, when
/// the server answers for one hash at a time and the common block is the lowest one that is looked
/// at. `feed` bounds the time of each question. The time of the whole step is not bounded here: a
/// limit for it is the caller's.
///
/// The wallet is used on a thread that may block, and is handed back with the answer. It is not
/// handed back when that thread ended in a panic; a caller that drops the future before its end has
/// no wallet either. In both cases the wallet is opened again from its file, where a scan and a
/// rewind are stored whole or not at all.
///
/// Dropping the future does not stop that thread: it may still be writing to the file. Wait for it
/// before the wallet is opened again. A caller that may have to stop waiting runs the step in a task
/// of its own (`tokio::spawn`), keeps the handle and awaits it, and neither drops nor aborts the
/// step.
pub async fn sync_step<F: BlockFeed>(
    wallet: Wallet,
    feed: &F,
    size: u32,
) -> (Option<Wallet>, Result<Progress, SyncError>) {
    let mut step = Step {
        wallet: Some(wallet),
        rewound_to: None,
    };
    let done = step.run(feed, size.clamp(1, MAX_BLOCKS)).await;
    let rewound_to = step.rewound_to;
    let done = done.map_err(|cause| SyncError { rewound_to, cause });
    (step.wallet, done)
}

/// What a step has at hand between two questions.
struct Step {
    /// `None` while a thread has it, and after that thread ended in a panic.
    wallet: Option<Wallet>,
    rewound_to: Option<u32>,
}

impl Step {
    async fn run<F: BlockFeed>(&mut self, feed: &F, size: u32) -> Result<Progress, SyncCause> {
        let mut base = self.with(|wallet| wallet.base()).await?;
        let tip = feed.tip().await.map_err(SyncCause::Source)?;
        if tip < base {
            return Err(SyncCause::TipBelow { tip, scanned: base });
        }
        let prior = match self.prior(feed, base).await {
            Err(SyncCause::Wallet(WalletError::HashDifference(_))) => {
                base = self.take_back(feed, base).await?;
                self.rewound_to = Some(base);
                self.prior(feed, base).await?
            }
            prior => prior?,
        };
        if tip == base {
            return Ok(self.progress(None, tip));
        }
        let asked = base.saturating_add(1)..=tip.min(base.saturating_add(size));
        let raw = feed.blocks(asked.clone()).await;
        let checked = check(asked, &prior, raw.map_err(SyncCause::Blocks)?)?;
        let scanned = checked.heights();
        self.with(move |wallet| wallet.scan(&checked)).await?;
        Ok(self.progress(Some(scanned), tip))
    }

    fn progress(&self, scanned: Option<RangeInclusive<u32>>, tip: u32) -> Progress {
        Progress {
            at_tip: scanned.as_ref().is_none_or(|heights| *heights.end() == tip),
            scanned,
            rewound_to: self.rewound_to,
        }
    }

    async fn prior<F: BlockFeed>(&mut self, feed: &F, base: u32) -> Result<Prior, SyncCause> {
        let state = feed.tree_state(base).await.map_err(SyncCause::Source)?;
        self.with(move |wallet| wallet.prior(&state)).await
    }

    /// Takes the wallet back to the highest block below `base` that the server has too, and returns
    /// the height reached. The wallet changes only when there is one.
    ///
    /// The hashes are asked from the top down. After an answer that was over a limit or late, the
    /// questions are for half as many, down to one.
    async fn take_back<F: BlockFeed>(&mut self, feed: &F, base: u32) -> Result<u32, SyncCause> {
        let lowest = base.saturating_sub(MAX_REWIND).max(1);
        let mut below = base;
        let mut size = SEARCH_BLOCKS;
        while below > lowest {
            let asked = below.saturating_sub(size).max(lowest)..=below.saturating_sub(1);
            let hashes = match feed.hashes(asked.clone()).await {
                Err(SourceError::TooMuch | SourceError::Deadline) if size > 1 => {
                    size /= 2;
                    continue;
                }
                answer => answer.map_err(SyncCause::Source)?,
            };
            // A missing hash is no sign of another chain.
            if !hashes.iter().map(|(height, _)| *height).eq(asked.clone()) {
                return Err(SyncCause::Source(SourceError::Answer("block hashes")));
            }
            below = *asked.start();
            let common = self.with(move |wallet| highest_common(wallet, &hashes));
            if let Some(common) = common.await? {
                return self.with(move |wallet| wallet.rewind(common)).await;
            }
        }
        Err(SyncCause::DeepReorg { scanned: base })
    }

    /// Runs `work` on a thread that may block.
    async fn with<T, E>(
        &mut self,
        work: impl FnOnce(&mut Wallet) -> Result<T, E> + Send + 'static,
    ) -> Result<T, SyncCause>
    where
        T: Send + 'static,
        E: Into<SyncCause> + Send + 'static,
    {
        let mut wallet = self.wallet.take().ok_or(SyncCause::Ended)?;
        let ran = tokio::task::spawn_blocking(move || {
            let done = work(&mut wallet);
            (wallet, done)
        });
        let (wallet, done) = ran.await.map_err(|_| SyncCause::Ended)?;
        self.wallet = Some(wallet);
        done.map_err(Into::into)
    }
}

/// The highest of these heights, given lowest first, at which the wallet has the same hash.
fn highest_common(
    wallet: &Wallet,
    hashes: &[(u32, [u8; HASH_BYTES])],
) -> Result<Option<u32>, WalletError> {
    for (height, hash) in hashes.iter().rev() {
        if wallet.hash_at(*height)? == Some(*hash) {
            return Ok(Some(*height));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use pay_core::datadir::DataDir;

    use super::*;

    #[tokio::test]
    async fn a_panic_ends_the_step_and_the_wallet_opens_again() {
        let tmp = tempfile::tempdir().unwrap();
        std::fs::set_permissions(tmp.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
        let mut step = Step {
            wallet: Some(Wallet::open(&dir).unwrap()),
            rewound_to: None,
        };
        let ended = step
            .with(|_| -> Result<(), SyncCause> { panic!("in the scan") })
            .await;
        assert!(matches!(ended, Err(SyncCause::Ended)), "{ended:?}");
        assert!(step.wallet.is_none());
        // Nothing runs without a wallet.
        let after = step.with(|wallet| wallet.base()).await;
        assert!(matches!(after, Err(SyncCause::Ended)), "{after:?}");
        Wallet::open(&dir).unwrap();
    }
}
