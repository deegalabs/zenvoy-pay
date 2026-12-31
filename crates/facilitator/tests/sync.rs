//! A turn of the watcher: the wallet is brought to the tip, then what it found is applied. A real
//! wallet file, and a server that answers as the test sets.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod world;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use facilitator::sync::{turn, Trouble, Turn, WalletSync, SYNC_LIMIT};
use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::params::TESTNET;
use world::support::{birthday, blocks, data_dir, key, scan, Blocks, Feed, HEIGHT};
use world::{pay, seed, world, Source, World, AMOUNT, NOW_MS};
use zcash_watch::{Place, SyncCause, Wallet, WalletScan};

/// The wallet file of `world`, with the two accounts.
fn wallet(world: &World) -> Wallet {
    wallet_in(&world.dir, &[0, 1])
}

/// The wallet file of `dir`, with these accounts added.
fn wallet_in(dir: &Arc<DataDir>, accounts: &[u32]) -> Wallet {
    let mut wallet = Wallet::open(dir).unwrap();
    for account in accounts {
        let key = key(seed(*account));
        wallet.import(*account, &key, &birthday(HEIGHT)).unwrap();
    }
    wallet
}

fn sync(world: &World, wallet: Wallet, source: Source) -> (WalletSync<Source>, Arc<Source>) {
    let source = Arc::new(source);
    let sync = WalletSync::new(Arc::clone(&world.dir), wallet, Arc::clone(&source));
    (sync, source)
}

async fn next(world: &mut World, sync: &mut WalletSync<Source>) -> Turn {
    turn(sync, &mut world.db, &TESTNET, &|| NOW_MS).await
}

/// The height of the wallet in the step. What a turn itself says is the last block it read, if any.
fn scanned(turn: &Turn) -> Option<u32> {
    turn.step.as_ref().unwrap().as_ref().unwrap().scanned
}

fn decided(turn: &Turn) -> Option<u32> {
    turn.step.as_ref().unwrap().as_ref().unwrap().decided
}

#[tokio::test]
async fn a_turn_scans_to_the_tip_and_applies_what_was_found() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    let first = [&paid];
    let mut contents: Vec<&[_]> = vec![&[]; 120];
    contents[4] = &first;
    // More blocks than one question may ask for.
    let source = Source::of(Feed::of(&blocks(HEIGHT, &contents)));
    source.place(&paid, Place::Mined(HEIGHT + 4));
    let (mut sync, _) = sync(&world, wallet(&world), source);
    let done = next(&mut world, &mut sync).await;
    assert!(done.synced.trouble.is_none(), "{:?}", done.synced);
    assert_eq!(done.synced.scanned, Some(HEIGHT + 119));
    assert_eq!(decided(&done), Some(HEIGHT + 119));
    assert_eq!(world.state(&invoice), State::Confirmed);
}

#[tokio::test]
async fn a_scan_that_takes_longer_than_a_run_is_waited_for_in_the_next() {
    let mut world = world();
    let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[&[], &[]])));
    source.open = tokio::sync::Semaphore::new(0);
    let (sync, source) = sync(&world, wallet(&world), source);
    let mut sync = sync.with_limit(Duration::from_millis(200));
    for _ in 0..2 {
        let done = next(&mut world, &mut sync).await;
        assert!(matches!(done.synced.trouble, Some(Trouble::StillRunning)));
        assert!(done.step.is_none() && sync.wallet().is_none());
    }
    // The caller may drop a turn too.
    let dropped = tokio::time::timeout(Duration::from_millis(50), next(&mut world, &mut sync));
    assert!(dropped.await.is_err());

    // One question is still open. The scan answers it, and the step of the watcher asks another.
    source.open.add_permits(2);
    let mut sync = sync.with_limit(SYNC_LIMIT);
    let done = next(&mut world, &mut sync).await;
    assert_eq!(done.synced.scanned, Some(HEIGHT + 1));
    assert_eq!(decided(&done), Some(HEIGHT + 1));
    assert_eq!(source.open.available_permits(), 0);
}

#[tokio::test]
async fn a_scan_that_ended_in_a_panic_starts_again_from_the_file() {
    let mut world = world();
    let source = Source::of(Feed::of(&blocks(HEIGHT, &[&[], &[]])));
    *source.panics.lock().unwrap() = true;
    let (mut sync, _) = sync(&world, wallet(&world), source);
    let done = next(&mut world, &mut sync).await;
    assert!(matches!(done.synced.trouble, Some(Trouble::Failed(_))));
    assert!(done.step.is_none());
    let done = next(&mut world, &mut sync).await;
    assert!(done.synced.trouble.is_none(), "{:?}", done.synced);
    assert_eq!(decided(&done), Some(HEIGHT + 1));
}

#[tokio::test]
async fn a_wallet_that_stopped_is_reported_and_tried_again() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let paid = pay(&invoice, AMOUNT);
    let first = [&paid];
    let chain = blocks(HEIGHT, &[&[], &[], &[], &first, &[]]);
    let other: Blocks = chain.fork(1, HEIGHT + 3, &[&first, &[], &[]]);
    let other = other.edited(HEIGHT + 3, |block| block.vtx[0].txid = vec![0xee; 32]);
    let mut wallet = wallet(&world);
    scan(&mut wallet, &chain);
    let (mut sync, source) = sync(&world, wallet, Source::of(Feed::of(&other)));
    for count in 1..=4 {
        let done = next(&mut world, &mut sync).await;
        let Some(Trouble::Stopped { runs, .. }) = &done.synced.trouble else {
            panic!("{:?}", done.synced);
        };
        assert_eq!(*runs, count);
        let text = done.synced.trouble.as_ref().unwrap().to_string();
        assert_eq!(text.contains("a new wallet file"), count >= 3, "{text}");
        // The rewind is in the turn it was made in.
        let rewound_to: &[u32] = if count == 1 { &[HEIGHT + 2] } else { &[] };
        assert_eq!(done.synced.rewound_to, rewound_to);
        assert_eq!(decided(&done), Some(HEIGHT + 2));
        assert_eq!(world.state(&invoice), State::Created);
    }

    // Another server has blocks the wallet can go on with, and the count starts again.
    let serve = |chain: &Blocks| *source.next.lock().unwrap() = Some(Arc::new(Feed::of(chain)));
    serve(&chain.fork(2, HEIGHT + 3, &[&[], &[], &[]]));
    let done = next(&mut world, &mut sync).await;
    assert!(done.synced.trouble.is_none(), "{:?}", done.synced);
    serve(&other);
    let done = next(&mut world, &mut sync).await;
    let first = matches!(done.synced.trouble, Some(Trouble::Stopped { runs: 1, .. }));
    assert!(first, "{:?}", done.synced);
}

#[tokio::test]
async fn a_turn_reports_that_the_wallet_was_taken_back() {
    let mut world = world();
    let chain = blocks(HEIGHT, &[&[][..]; 6]);
    let mut wallet = wallet(&world);
    scan(&mut wallet, &chain);
    let other = chain.fork(1, HEIGHT + 3, &[&[][..]; 5]);
    let (mut sync, _) = sync(&world, wallet, Source::of(Feed::of(&other)));
    let done = next(&mut world, &mut sync).await;
    assert_eq!(done.synced.rewound_to, [HEIGHT + 2]);
    assert_eq!(done.synced.scanned, Some(HEIGHT + 7));
    assert!(done.synced.trouble.is_none(), "{:?}", done.synced);
}

#[tokio::test]
async fn a_block_that_is_not_given_is_found_one_block_at_a_time() {
    let mut world = world();
    let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[&[][..]; 120])));
    // The tip is far above the wallet, which is no reason to leave out the step.
    source.missing = Some(HEIGHT + 7);
    let (mut sync, _) = sync(&world, wallet(&world), source);
    for _ in 0..2 {
        let done = next(&mut world, &mut sync).await;
        assert!(matches!(done.synced.trouble, Some(Trouble::Failed(_))));
    }
    for _ in 0..2 {
        let done = next(&mut world, &mut sync).await;
        let found = matches!(done.synced.trouble,
            Some(Trouble::Block { height, .. }) if height == HEIGHT + 7);
        assert!(found, "{:?}", done.synced);
        assert_eq!(decided(&done), Some(HEIGHT + 6));
    }
}

/// A long scan makes the tip that is read after it no older.
#[tokio::test]
async fn the_tip_has_the_time_after_the_scan() {
    let mut world = world();
    let source = Source::of(Feed::of(&blocks(HEIGHT, &[&[], &[]])));
    let (mut sync, source) = sync(&world, wallet(&world), source);
    source.take_questions();
    // The clock says how many questions were asked before it was read.
    let asked = std::sync::atomic::AtomicI64::new(0);
    let clock = || {
        let questions = source.take_questions();
        assert!(questions.contains(&"blocks"), "{questions:?}");
        asked.fetch_add(1, Ordering::SeqCst);
        NOW_MS + 90_000
    };
    let done = turn(&mut sync, &mut world.db, &TESTNET, &clock).await;
    assert!(done.is_good());
    assert_eq!(asked.load(Ordering::SeqCst), 1);
    assert_eq!(source.take_questions().first(), Some(&"tip"));
    let read = world.texts("SELECT cast(tip_read_at_ms AS TEXT) FROM scan");
    assert_eq!(read, [(NOW_MS + 90_000).to_string()]);
}

#[tokio::test]
async fn a_scan_that_is_still_at_work_is_waited_for_at_the_end() {
    for (panics, missing) in [(false, None), (true, None), (false, Some(HEIGHT + 1))] {
        waits_for_the_scan(panics, missing).await;
    }
}

/// `panics` says whether the scan ends so, after its turn. The one who waits is told. A `missing` block
/// ends it with an error, which is no failure of the program: the next start scans again.
async fn waits_for_the_scan(panics: bool, missing: Option<u32>) {
    let mut world = world();
    let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[&[], &[]])));
    source.open = tokio::sync::Semaphore::new(0);
    source.missing = missing;
    let (sync, source) = sync(&world, wallet(&world), source);
    let mut sync = sync.with_limit(Duration::from_millis(50));
    let done = next(&mut world, &mut sync).await;
    assert!(matches!(done.synced.trouble, Some(Trouble::StillRunning)));
    let is_over = Arc::new(AtomicBool::new(false));
    let over = Arc::clone(&is_over);
    let end = tokio::spawn(async move {
        let ended = sync.finish().await;
        over.store(true, Ordering::SeqCst);
        ended.is_ok()
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!is_over.load(Ordering::SeqCst));
    *source.panics.lock().unwrap() = panics;
    source.open.add_permits(1);
    assert_eq!(end.await.unwrap(), !panics);
    if panics || missing.is_some() {
        return;
    }
    let wallet = Wallet::open(&world.dir).unwrap();
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));

    // Without one there is nothing to wait for.
    WalletSync::new(Arc::clone(&world.dir), wallet, source)
        .finish()
        .await
        .unwrap();
}

/// The name of the threads on which the wallet panics.
const PANICS: &str = "the wallet panics here";

/// Panics where the wallet library first tells of its work, on the threads with that name only.
struct PanicsInTheWallet;

impl tracing::Subscriber for PanicsInTheWallet {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        assert_ne!(std::thread::current().name(), Some(PANICS));
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, _: &tracing::Event<'_>) {}
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

/// The task of the scan ends without a panic then. Only what it returns tells of it.
#[test]
fn a_panic_in_the_wallet_is_told_to_the_one_who_waits_for_the_scan() {
    tracing::subscriber::set_global_default(PanicsInTheWallet).unwrap();
    // The scan task runs on the thread of this test, and the wallet on the others.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .thread_name(PANICS)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let mut world = world();
        let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[&[], &[]])));
        source.open = tokio::sync::Semaphore::new(0);
        let (sync, source) = sync(&world, wallet(&world), source);
        let mut sync = sync.with_limit(Duration::from_millis(50));
        let done = next(&mut world, &mut sync).await;
        assert!(matches!(done.synced.trouble, Some(Trouble::StillRunning)));
        source.open.add_permits(1);
        let ended = sync.finish().await;
        assert!(matches!(ended, Err(SyncCause::Ended)), "{ended:?}");
        let wallet = Wallet::open(&world.dir).unwrap();
        assert_eq!(wallet.fully_scanned().unwrap(), None);
    });
}

/// What a payout and an answer to a call may rest on.
#[tokio::test]
async fn a_turn_is_good_only_with_the_wallet_at_the_tip_and_a_step_that_ended() {
    let mut world = world();
    let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[&[][..]; 9])));
    source.missing = Some(HEIGHT + 7);
    let (mut behind, _) = sync(&world, wallet(&world), source);
    // The blocks below the missing one are found one at a time, and then only the trouble is left.
    for _ in 0..3 {
        next(&mut world, &mut behind).await;
    }
    let done = next(&mut world, &mut behind).await;
    assert!(done.synced.trouble.is_some());
    assert!(matches!(&done.step, Some(Ok(step)) if step.scanned.is_some()));
    assert!(!done.is_good());
    drop(behind);

    let source = Source::of(Feed::of(&blocks(HEIGHT, &[&[][..]; 9])));
    let (mut sync, _) = sync(&world, Wallet::open(&world.dir).unwrap(), source);
    assert!(next(&mut world, &mut sync).await.is_good());
    world.change(
        "CREATE TRIGGER broken BEFORE UPDATE ON scan BEGIN SELECT RAISE(ABORT, 'broken'); END",
    );
    let done = next(&mut world, &mut sync).await;
    assert!(done.synced.trouble.is_none() && !done.is_good());
    world.change("DROP TRIGGER broken");
    let mut done = next(&mut world, &mut sync).await;
    assert!(done.is_good());
    done.step.as_mut().unwrap().as_mut().unwrap().scanned = None;
    assert!(!done.is_good());
    done.step = None;
    assert!(!done.is_good());
}

/// The service runs a turn in a task.
#[test]
fn a_turn_can_run_in_a_task() {
    fn moves<T: Send>(_: &T) {}
    let mut world = world();
    let source = Source::of(Feed::of(&blocks(HEIGHT, &[&[]])));
    let (mut sync, _) = sync(&world, wallet(&world), source);
    moves(&turn(&mut sync, &mut world.db, &TESTNET, &|| NOW_MS));
}

/// A payment that the chain does not have any more is not counted from its old block, whichever wallet
/// file comes after the reorganisation that the old one could not follow.
#[tokio::test]
async fn a_wallet_file_from_another_time_brings_no_old_payment_back() {
    // `None` is a new file. The others scanned the old chain up to this height, as a copy from then.
    for copied_at in [None, Some(0), Some(50)] {
        let mut world = world();
        let invoice = world.issue(0, HEIGHT);
        let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
        let (one, two) = ([&first], [&second]);
        let mut contents: Vec<&[_]> = vec![&[]; 159];
        contents[1] = &one;
        let old = blocks(HEIGHT, &contents);
        let mut contents: Vec<&[_]> = vec![&[]; 160];
        contents[131] = &two;
        let new = old.fork(1, HEIGHT + 1, &contents);

        let (_other, dir) = data_dir();
        let mut other = wallet_in(&dir, &[0, 1]);
        if let Some(height) = copied_at {
            scan(&mut other, &Blocks(old.0[..=height].to_vec()));
        }

        let source = Source::of(Feed::of(&old));
        source.place(&first, Place::Mined(HEIGHT + 1));
        source.place(&second, Place::Mined(HEIGHT + 132));
        let (mut sync, source) = sync(&world, wallet(&world), source);
        for _ in 0..2 {
            next(&mut world, &mut sync).await;
        }
        assert_eq!(world.state(&invoice), State::UnderReview);
        *source.next.lock().unwrap() = Some(Arc::new(Feed::of(&new)));
        let done = next(&mut world, &mut sync).await;
        assert!(matches!(done.synced.trouble, Some(Trouble::Stopped { .. })));
        drop(sync);

        // The source repeats the old block of the first payment.
        let mut sync = WalletSync::new(dir, other, source);
        for _ in 0..3 {
            let done = next(&mut world, &mut sync).await;
            // In one turn, so no step sees the wallet on its way.
            assert_eq!(scanned(&done), Some(HEIGHT + 160), "{copied_at:?}");
            let state = world.state(&invoice);
            assert_eq!(state, State::UnderReview, "{copied_at:?}");
        }
    }
}

/// The first half of a payment is below every block that is still read when the account comes back.
#[tokio::test]
async fn an_account_that_was_missing_from_the_wallet_brings_its_payments_back() {
    let mut world = world();
    let invoice = world.issue(0, HEIGHT);
    let (first, second) = (pay(&invoice, AMOUNT / 2), pay(&invoice, AMOUNT / 2));
    let (one, two) = ([&first], [&second]);
    let mut contents: Vec<&[_]> = vec![&[]; 158];
    contents[1] = &one;
    let long = blocks(HEIGHT, &contents);
    let short = Blocks(long.0[..=133].to_vec());
    let mut contents: Vec<&[_]> = vec![&[]; 34];
    contents[6] = &two;
    let last = long.fork(1, HEIGHT + 126, &contents);

    let source = Source::of(Feed::of(&short));
    source.place(&first, Place::Mined(HEIGHT + 1));
    source.place(&second, Place::Mined(HEIGHT + 132));
    let (mut sync, source) = sync(&world, wallet(&world), source);
    next(&mut world, &mut sync).await;
    drop(sync);
    let serve = |chain: &Blocks| *source.next.lock().unwrap() = Some(Arc::new(Feed::of(chain)));

    let (_other, dir) = data_dir();
    let without = wallet_in(&dir, &[1]);
    let mut sync = WalletSync::new(Arc::clone(&dir), without, Arc::clone(&source));
    serve(&long);
    for _ in 0..3 {
        next(&mut world, &mut sync).await;
    }
    drop(sync);
    assert_eq!(world.state(&invoice), State::UnderReview);

    let with = wallet_in(&dir, &[0]);
    let mut sync = WalletSync::new(dir, with, Arc::clone(&source));
    serve(&last);
    // The wallet reads the blocks again for the account, and follows the reorganisation.
    let mut done = next(&mut world, &mut sync).await;
    for _ in 0..3 {
        done = next(&mut world, &mut sync).await;
    }
    assert!(done.synced.trouble.is_none(), "{:?}", done.synced);
    assert_eq!(scanned(&done), Some(HEIGHT + 159));
    assert_eq!(world.state(&invoice), State::Confirmed);
}
