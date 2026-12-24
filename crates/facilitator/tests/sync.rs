//! A turn of the watcher: the wallet is brought to the tip, then what it found is applied. A real
//! wallet file, and a server that answers as the test sets.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod world;

use std::sync::Arc;
use std::time::Duration;

use facilitator::sync::{turn, Trouble, Turn, WalletSync, SYNC_LIMIT};
use pay_core::invoice::State;
use pay_core::params::TESTNET;
use world::support::{birthday, blocks, key, scan, Blocks, Feed, HEIGHT};
use world::{pay, seed, world, Source, World, AMOUNT, NOW_MS};
use zcash_watch::{Place, Wallet};

/// The wallet file of `world`, with the two accounts.
fn wallet(world: &World) -> Wallet {
    let mut wallet = Wallet::open(&world.dir).unwrap();
    for account in [0, 1] {
        let key = key(seed(account));
        wallet.import(account, &key, &birthday(HEIGHT)).unwrap();
    }
    wallet
}

fn sync(world: &World, wallet: Wallet, source: Source) -> (WalletSync<Source>, Arc<Source>) {
    let source = Arc::new(source);
    let sync = WalletSync::new(Arc::clone(&world.dir), wallet, Arc::clone(&source));
    (sync, source)
}

async fn next(world: &mut World, sync: &mut WalletSync<Source>) -> Turn {
    turn(sync, &mut world.db, &TESTNET, NOW_MS).await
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

/// The service runs a turn in a task.
#[test]
fn a_turn_can_run_in_a_task() {
    fn moves<T: Send>(_: &T) {}
    let mut world = world();
    let source = Source::of(Feed::of(&blocks(HEIGHT, &[&[]])));
    let (mut sync, _) = sync(&world, wallet(&world), source);
    moves(&turn(&mut sync, &mut world.db, &TESTNET, NOW_MS));
}
