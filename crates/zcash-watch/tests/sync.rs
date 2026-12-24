//! The step that brings a wallet to the tip, against a server made in the test.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::ops::RangeInclusive;
use std::sync::Arc;
use std::time::Duration;

use pay_core::datadir::DataDir;
use support::{
    birthday, block_hash, blocks, data_dir, key, memo, scan, transaction, Asked, Blocks, Feed,
    Hashes, Pool, TestTransaction, Transfer, HEIGHT,
};
use zcash_watch::{
    next_size, sync_step, AccountKeys, BlockError, Detected, Flaw, Progress, SourceError,
    SyncCause, SyncError, Wallet, WalletError, WalletScan, MAX_BLOCKS, MAX_REWIND,
};

type Transactions<'a> = &'a [&'a TestTransaction];

fn pay(seed: u8) -> TestTransaction {
    pay_in(Pool::Paid, seed)
}

fn pay_in(pool: Pool, seed: u8) -> TestTransaction {
    let to = Transfer {
        owner: seed,
        sender: None,
        receiver: key(seed).address(0).unwrap().receiver,
        value_zat: 1_000,
        memo: memo("test"),
    };
    transaction(pool, &[to])
}

fn wallet() -> (tempfile::TempDir, Arc<DataDir>, Wallet) {
    let (tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    (tmp, dir, wallet)
}

fn detected(transaction: &TestTransaction, height: u32) -> Detected {
    Detected {
        txid: transaction.txid,
        height,
    }
}

/// A step that hands the wallet back.
async fn step(wallet: Wallet, feed: &Feed, size: u32) -> (Wallet, Result<Progress, SyncError>) {
    let (wallet, done) = sync_step(wallet, feed, size).await;
    (wallet.unwrap(), done)
}

/// What the wallet says of the chain: the last block, its hash and what was found.
fn says(wallet: &Wallet) -> (u32, Option<[u8; 32]>, Vec<Detected>) {
    let base = wallet.base().unwrap();
    let hash = wallet.hash_at(base).unwrap();
    (base, hash, wallet.detected_since(0).unwrap())
}

/// Blocks that all change the tree of the pool of payments, with a payment to the account in the
/// first and in the last.
fn long_chain(length: usize) -> (Blocks, [TestTransaction; 2]) {
    let (stranger, first, last) = (pay(9), pay(1), pay(1));
    let each = [&stranger];
    let (to_first, to_last) = ([&first], [&last]);
    let mut contents: Vec<Transactions> = vec![&each; length];
    contents[0] = &to_first;
    contents[length - 1] = &to_last;
    let chain = blocks(HEIGHT, &contents).apart();
    (chain, [first, last])
}

/// The chain with its last `depth` blocks replaced and one more on it. The account is paid in the
/// first and in the last of the new ones.
fn replaced(chain: &Blocks, depth: u32) -> (Blocks, [TestTransaction; 2]) {
    let (first, last) = (pay(1), pay(1));
    let (to_first, to_last) = ([&first], [&last]);
    let length = usize::try_from(depth).unwrap() + 1;
    let mut contents: Vec<Transactions> = vec![&[]; length];
    contents[0] = &to_first;
    contents[length - 1] = &to_last;
    let fork = chain.fork(1, chain.last() + 1 - depth, &contents);
    (fork, [first, last])
}

#[tokio::test]
async fn a_new_wallet_is_brought_to_the_tip_in_one_step() {
    let (_tmp, _dir, wallet) = wallet();
    let paid = pay(1);
    let feed = Feed::of(&blocks(HEIGHT, &[&[], &[&paid], &[]]));
    // The step can be a task of its own.
    let task = tokio::spawn(async move { sync_step(wallet, &feed, MAX_BLOCKS).await });
    let (wallet, done) = task.await.unwrap();
    let whole = Progress {
        scanned: Some(HEIGHT..=HEIGHT + 2),
        rewound_to: None,
        at_tip: true,
    };
    assert_eq!(done.unwrap(), whole);
    let found = wallet.unwrap().detected_since(0).unwrap();
    assert_eq!(found, [detected(&paid, HEIGHT + 1)]);
}

#[tokio::test]
async fn three_steps_end_where_one_pass_ends() {
    let (chain, _) = long_chain(250);
    let feed = Feed::of(&chain);
    let (_tmp, _dir, mut stepped) = wallet();
    let mut ends = Vec::new();
    for _ in 0..3 {
        let done;
        (stepped, done) = step(stepped, &feed, MAX_BLOCKS).await;
        let done = done.unwrap();
        ends.push((done.scanned.unwrap(), done.at_tip));
    }
    assert_eq!(
        ends,
        [
            (HEIGHT..=HEIGHT + 98, false),
            (HEIGHT + 99..=HEIGHT + 197, false),
            (HEIGHT + 198..=HEIGHT + 249, true),
        ]
    );
    // The other wallet takes the blocks with sizes that end elsewhere.
    let (_tmp, _dir, mut other) = wallet();
    for size in [1, 77, 99, 73] {
        (other, _) = step(other, &feed, size).await;
    }
    assert_eq!(says(&stepped), says(&other));
    assert_eq!(says(&stepped).2.len(), 2);
    for height in HEIGHT..HEIGHT + 250 {
        assert_eq!(
            stepped.hash_at(height).unwrap(),
            other.hash_at(height).unwrap()
        );
    }
}

/// The size is at least one block and at most [`MAX_BLOCKS`], whatever the caller gives.
#[tokio::test]
async fn a_size_out_of_range_is_brought_into_it() {
    let (chain, _) = long_chain(120);
    let feed = Feed::of(&chain);
    for (size, last) in [(0, HEIGHT), (u32::MAX, HEIGHT + MAX_BLOCKS - 1)] {
        let (_tmp, _dir, wallet) = wallet();
        let (_, done) = step(wallet, &feed, size).await;
        assert_eq!(done.unwrap().scanned, Some(HEIGHT..=last));
    }
}

/// Only the state is asked there: it says whether the last block is still the one of the server.
#[tokio::test]
async fn nothing_is_scanned_at_the_tip() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[], &[]]);
    scan(&mut wallet, &chain);
    let feed = Feed::of(&chain);
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let nothing = Progress {
        scanned: None,
        rewound_to: None,
        at_tip: true,
    };
    assert_eq!(done.unwrap(), nothing);
    assert_eq!(feed.asked(), [Asked::Tip, Asked::State(HEIGHT + 1)]);
}

/// The server has other blocks up to the same height. The step does not end at the tip before it
/// has them.
#[tokio::test]
async fn blocks_replaced_at_the_same_height_are_taken_back_and_scanned_again() {
    let (chain, [kept, _]) = long_chain(20);
    for depth in [1, 7] {
        let (_tmp, _dir, mut wallet) = wallet();
        scan(&mut wallet, &chain);
        let mut other = replaced(&chain, depth).0;
        other.0.pop();
        assert_eq!(other.last(), chain.last());
        let (wallet, done) = step(wallet, &Feed::of(&other), MAX_BLOCKS).await;
        let common = chain.last() - depth;
        let whole = Progress {
            scanned: Some(common + 1..=other.last()),
            rewound_to: Some(common),
            at_tip: true,
        };
        assert_eq!(done.unwrap(), whole, "{depth}");
        let (base, hash, found) = says(&wallet);
        assert_eq!(hash, Some(block_hash(1, base)));
        assert_eq!(found[0], detected(&kept, HEIGHT));
        assert_eq!(found.len(), 2);
    }
}

/// Without the state there is nothing to compare, so the step does not say it is at the tip.
#[tokio::test]
async fn a_tip_that_was_not_compared_is_not_reported() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[], &[]]);
    scan(&mut wallet, &chain);
    let mut feed = Feed::of(&chain);
    feed.answers = 1;
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Source(SourceError::Unavailable)),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_tip_that_goes_down_is_reported_and_takes_nothing_back() {
    let (_tmp, _dir, mut wallet) = wallet();
    let (chain, _) = long_chain(5);
    scan(&mut wallet, &chain);
    let before = says(&wallet);
    let mut feed = Feed::of(&chain.fork(1, HEIGHT + 2, &[&[]]));
    feed.tip = HEIGHT + 2;
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::TipBelow { tip, scanned }
            if tip == HEIGHT + 2 && scanned == HEIGHT + 4),
        "{refused:?}"
    );
    assert_eq!(says(&wallet), before);
    assert_eq!(feed.asked(), [Asked::Tip]);
}

/// The questions for hashes a feed was asked.
fn searched(feed: &Feed) -> Vec<RangeInclusive<u32>> {
    let ranges = feed.asked().into_iter().filter_map(|asked| match asked {
        Asked::Hashes(range) => Some(range),
        _ => None,
    });
    ranges.collect()
}

/// A wallet is taken back once, to the last block it has in common with the server, and goes on
/// from there in the same step.
#[tokio::test]
async fn replaced_blocks_are_taken_back_and_scanned_again() {
    let (chain, [kept, lost]) = long_chain(120);
    for depth in [1, 98, 99] {
        let (_tmp, _dir, mut wallet) = wallet();
        scan(&mut wallet, &chain);
        let (other, [first, second]) = replaced(&chain, depth);
        let feed = Feed::of(&other);
        let (mut wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
        let common = chain.last() - depth;
        let end = other.last().min(common + MAX_BLOCKS);
        let whole = Progress {
            scanned: Some(common + 1..=end),
            rewound_to: Some(common),
            at_tip: end == other.last(),
        };
        assert_eq!(done.unwrap(), whole, "{depth}");
        // From the top down, and not further than the block both have.
        let last = chain.last();
        let mut asked = vec![Asked::Tip, Asked::State(last)];
        let ranges = [(25, 1), (50, 26), (75, 51), (99, 76)];
        let near = ranges.iter().filter(|(_, high)| *high <= depth);
        asked.extend(near.map(|(low, high)| Asked::Hashes(last - low..=last - high)));
        asked.push(Asked::State(common));
        asked.push(Asked::Blocks(common + 1..=end));
        assert_eq!(feed.asked()[..asked.len()], asked);
        if end < other.last() {
            (wallet, _) = step(wallet, &feed, MAX_BLOCKS).await;
        }
        let (base, hash, found) = says(&wallet);
        assert_eq!(base, other.last());
        assert_eq!(hash, Some(block_hash(1, base)));
        let expected = [
            detected(&kept, HEIGHT),
            detected(&first, common + 1),
            detected(&second, other.last()),
        ];
        assert_eq!(found, expected, "{depth}");
        assert!(!found.iter().any(|f| f.txid == lost.txid));
    }
}

#[tokio::test]
async fn a_reorganisation_deeper_than_the_bound_leaves_the_wallet_as_it_was() {
    let (chain, _) = long_chain(120);
    for depth in [100, 101] {
        let (_tmp, _dir, mut wallet) = wallet();
        scan(&mut wallet, &chain);
        let before = says(&wallet);
        let feed = Feed::of(&replaced(&chain, depth).0);
        let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
        let refused = done.unwrap_err();
        assert_eq!(refused.rewound_to, None);
        assert!(
            matches!(refused.cause, SyncCause::DeepReorg { scanned } if scanned == chain.last()),
            "{refused:?}"
        );
        assert_eq!(says(&wallet), before);
        // All 99 were compared.
        let heights: u32 = searched(&feed).into_iter().map(|r| r.count() as u32).sum();
        assert_eq!(heights, MAX_REWIND);
    }
}

/// An answer that is late or too large is asked again for fewer heights, down to one.
#[tokio::test]
async fn the_search_asks_for_fewer_hashes_after_a_late_or_a_large_answer() {
    let (chain, _) = long_chain(120);
    let (other, _) = replaced(&chain, 40);
    for error in [SourceError::TooMuch, SourceError::Deadline] {
        for most in [12, 1] {
            let (_tmp, _dir, mut wallet) = wallet();
            scan(&mut wallet, &chain);
            let mut feed = Feed::of(&other);
            feed.most_hashes = Some((most, error.clone()));
            let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
            let done = done.unwrap();
            assert_eq!(done.rewound_to, Some(chain.last() - 40), "{error} {most}");
        }
        // One hash is the smallest question.
        let (_tmp, _dir, mut wallet) = wallet();
        scan(&mut wallet, &chain);
        let before = says(&wallet);
        let mut feed = Feed::of(&other);
        feed.most_hashes = Some((0, error.clone()));
        let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
        let refused = done.unwrap_err();
        assert!(
            matches!(&refused.cause, SyncCause::Source(cause) if *cause == error),
            "{refused:?}"
        );
        assert!(!refused.wants_fewer());
        assert_eq!(says(&wallet), before);
        let sizes: Vec<usize> = searched(&feed).into_iter().map(Iterator::count).collect();
        assert_eq!(sizes, [25, 12, 6, 3, 1]);
    }
}

/// The most questions of one step: the longest search, one hash at a time, that still finds a block.
#[tokio::test]
async fn a_step_asks_at_most_107_questions() {
    let (chain, _) = long_chain(120);
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let mut feed = Feed::of(&replaced(&chain, MAX_REWIND).0);
    feed.most_hashes = Some((1, SourceError::Deadline));
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let done = done.unwrap();
    assert_eq!(done.rewound_to, Some(chain.last() - MAX_REWIND));
    assert!(done.scanned.is_some());
    // Four questions were for more than one hash.
    assert_eq!(searched(&feed).len(), 4 + 99);
    assert_eq!(feed.asked().len(), 107);
}

/// Block 0 is not asked for: every chain of a network has it.
#[tokio::test]
async fn the_search_ends_above_the_first_block_of_the_network() {
    let chain = blocks(5, &[&[], &[], &[]]);
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(5)).unwrap();
    scan(&mut wallet, &chain);
    let feed = Feed::of(&chain.fork(1, 5, &[&[], &[], &[]]));
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::DeepReorg { scanned: 7 }),
        "{refused:?}"
    );
    assert_eq!(searched(&feed).first(), Some(&(1..=6)));
    assert_eq!(searched(&feed).len(), 1);
}

/// Hashes that are missing say nothing about the chain of the server: the answer is refused, and
/// the wallet can go on with the next one.
#[tokio::test]
async fn an_answer_without_every_hash_that_was_asked_is_refused() {
    let (chain, _) = long_chain(120);
    let (other, _) = replaced(&chain, 40);
    let last = chain.last();
    let of = |heights: RangeInclusive<u32>, branch| -> Hashes {
        heights.map(|at| (at, block_hash(branch, at))).collect()
    };
    let mut twice = of(last - 25..=last - 2, 0);
    twice.push(twice[23]);
    let mut turned = of(last - 25..=last - 1, 0);
    turned.reverse();
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let before = says(&wallet);
    for (what, hashes) in [
        ("none", Vec::new()),
        ("the lowest is missing", of(last - 24..=last - 1, 0)),
        ("the highest is missing", of(last - 25..=last - 2, 1)),
        ("one is there twice", twice),
        ("the highest first", turned),
        ("one more", of(last - 25..=last, 0)),
        ("out of the range", of(last - 101..=last - 100, 0)),
    ] {
        let mut feed = Feed::of(&other);
        feed.hashes = Some(Ok(hashes));
        let done;
        (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
        let refused = done.unwrap_err();
        assert!(
            matches!(refused.cause, SyncCause::Source(SourceError::Answer(_))),
            "{what}: {refused:?}"
        );
        assert_eq!(says(&wallet), before, "{what}");
    }
    let (_, done) = step(wallet, &Feed::of(&other), MAX_BLOCKS).await;
    assert_eq!(done.unwrap().rewound_to, Some(last - 40));
}

/// No scanned block is left to go back to when the first one was replaced.
#[tokio::test]
async fn a_reorganisation_that_reaches_the_birthday_leaves_the_wallet_as_it_was() {
    let (chain, _) = long_chain(5);
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let before = says(&wallet);
    let feed = Feed::of(&replaced(&chain, 5).0);
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::DeepReorg { .. }),
        "{refused:?}"
    );
    assert_eq!(says(&wallet), before);
    // One block less can be taken back.
    let feed = Feed::of(&replaced(&chain, 4).0);
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    assert_eq!(done.unwrap().rewound_to, Some(HEIGHT));
}

/// The blocks of the largest step can all be replaced: the wallet goes back below them.
#[tokio::test]
async fn a_whole_step_of_replaced_blocks_is_taken_back() {
    let (chain, _) = long_chain(120);
    let mut held = chain.clone();
    held.0.truncate(10);
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &held);
    let contents: Vec<Transactions> = vec![&[]; 110];
    let other = Feed::of(&held.fork(1, held.last() + 1, &contents));
    let (wallet, done) = step(wallet, &other, MAX_BLOCKS).await;
    assert_eq!(done.unwrap().rewound_to, None);
    let (wallet, done) = step(wallet, &Feed::of(&chain), MAX_BLOCKS).await;
    assert_eq!(done.unwrap().rewound_to, Some(held.last()));
    assert_eq!(wallet.base().unwrap(), held.last() + MAX_BLOCKS);
}

/// A payment in a replaced block that is mined again elsewhere is listed at its new height.
#[tokio::test]
async fn a_payment_that_moves_is_detected_at_its_new_height() {
    let (_tmp, _dir, mut wallet) = wallet();
    let moved = pay(1);
    let chain = blocks(HEIGHT, &[&[], &[], &[&moved]]);
    scan(&mut wallet, &chain);
    let at = |wallet: &Wallet| wallet.detected_since(0).unwrap();
    assert_eq!(at(&wallet), [detected(&moved, HEIGHT + 2)]);
    let feed = Feed::of(&chain.fork(1, HEIGHT + 1, &[&[&moved], &[], &[]]));
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    assert_eq!(done.unwrap().rewound_to, Some(HEIGHT));
    assert_eq!(at(&wallet), [detected(&moved, HEIGHT + 1)]);
}

/// The step ends while it waits for the hashes: nothing was stored, and the first step after the
/// file is opened again takes the wallet back.
#[tokio::test]
async fn a_step_stopped_in_the_search_is_made_up_after_a_restart() {
    let (_tmp, dir, mut wallet) = wallet();
    let (chain, _) = long_chain(5);
    scan(&mut wallet, &chain);
    let before = says(&wallet);
    let mut feed = Feed::of(&replaced(&chain, 2).0);
    feed.silent = true;
    tokio::select! {
        ended = sync_step(wallet, &feed, MAX_BLOCKS) => panic!("{ended:?}"),
        () = async {
            while searched(&feed).is_empty() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {}
    }

    let wallet = Wallet::open(&dir).unwrap();
    assert_eq!(says(&wallet), before);
    feed.silent = false;
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    assert_eq!(done.unwrap().rewound_to, Some(chain.last() - 2));
    assert_eq!(wallet.base().unwrap(), chain.last() + 1);
}

/// The server is gone after the wallet was taken back. The error carries the height, and the step
/// after a restart goes on from it.
#[tokio::test]
async fn an_error_after_the_wallet_was_taken_back_says_how_far() {
    let (chain, _) = long_chain(5);
    let other = replaced(&chain, 2).0;
    let common = chain.last() - 2;
    for answers in [3, 4] {
        let (_tmp, dir, mut wallet) = wallet();
        scan(&mut wallet, &chain);
        let mut feed = Feed::of(&other);
        feed.answers = answers;
        let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
        let refused = done.unwrap_err();
        assert_eq!(refused.rewound_to, Some(common));
        assert!(refused.to_string().contains(&common.to_string()));
        assert_eq!(wallet.base().unwrap(), common);
        drop(wallet);

        let wallet = Wallet::open(&dir).unwrap();
        let (_, done) = step(wallet, &Feed::of(&other), MAX_BLOCKS).await;
        let done = done.unwrap();
        assert_eq!(done.rewound_to, None);
        assert_eq!(done.scanned, Some(common + 1..=other.last()));
    }
}

/// The server answers with another chain each time. A step takes the wallet back once.
#[tokio::test]
async fn a_step_takes_the_wallet_back_once() {
    let (_tmp, _dir, mut wallet) = wallet();
    let (chain, _) = long_chain(5);
    scan(&mut wallet, &chain);
    let mut feed = Feed::of(&replaced(&chain, 1).0);
    let low = HEIGHT + 2;
    // The hash of a block the wallet holds, and a state of another chain there.
    feed.chain = feed.chain.fork(2, low, &[&[], &[], &[], &[]]);
    let mut hashes: Hashes = (low - 23..=low).map(|at| (at, block_hash(0, at))).collect();
    hashes.push((low + 1, block_hash(2, low + 1)));
    feed.hashes = Some(Ok(hashes));
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert_eq!(refused.rewound_to, Some(low));
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::HashDifference(at)) if at == low),
        "{refused:?}"
    );
    assert_eq!(wallet.base().unwrap(), low);
    assert_eq!(searched(&feed).len(), 1);
}

/// The hashes are those of the wallet's chain and the note trees are not.
#[tokio::test]
async fn other_note_trees_with_the_right_hash_take_nothing_back() {
    let (_tmp, _dir, mut wallet) = wallet();
    let (chain, _) = long_chain(5);
    let mut held = chain.clone();
    held.0.truncate(3);
    scan(&mut wallet, &held);
    let before = says(&wallet);
    let mut feed = Feed::of(&chain);
    let mut state = chain.state_at(HEIGHT + 2);
    state.ironwood_tree = long_chain(3).0.state_at(HEIGHT + 2).ironwood_tree;
    feed.state = Some(state);
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::NoteTree(at)) if at == HEIGHT + 2),
        "{refused:?}"
    );
    assert_eq!(says(&wallet), before);
    assert_eq!(searched(&feed), []);
}

/// A block whose content the wallet library refuses, with hashes that follow the wallet.
#[tokio::test]
async fn a_block_the_library_refuses_takes_nothing_back() {
    let (_tmp, _dir, mut wallet) = wallet();
    let (chain, _) = long_chain(5);
    let mut held = chain.clone();
    held.0.truncate(2);
    scan(&mut wallet, &held);
    let before = says(&wallet);
    let feed = Feed::of(&chain.edited(HEIGHT + 3, |block| {
        block.vtx[0].ironwood_actions[0].cmx = vec![0xff; 32];
    }));
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::Library(_))),
        "{refused:?}"
    );
    assert_eq!(refused.rewound_to, None);
    // Not even the good block before it is kept.
    assert_eq!(says(&wallet), before);
}

/// The wallet keeps the note of a payment that was taken back. When another chain has the same note
/// under another transaction id, no scan of this wallet goes past it, and a new wallet file does.
#[tokio::test]
async fn a_held_note_under_another_transaction_stops_the_wallet() {
    for (pool, later) in [
        (Pool::Paid, 0),
        (Pool::Paid, 3),
        (Pool::Older, 0),
        (Pool::Older, 3),
    ] {
        let paid = pay_in(pool, 1);
        let to_first = [&paid];
        let mut contents: Vec<Transactions> = vec![&[]; 8];
        contents[5] = &to_first;
        let chain = blocks(HEIGHT, &contents);
        let mut contents: Vec<Transactions> = vec![&[]; 20];
        contents[later] = &to_first;
        let at = HEIGHT + 5 + u32::try_from(later).unwrap();
        let other = chain.fork(1, HEIGHT + 5, &contents);
        let other = Feed::of(&other.edited(at, |block| block.vtx[0].txid = vec![0xee; 32]));

        let (_tmp, _dir, mut held) = wallet();
        scan(&mut held, &chain);
        for rewound_to in [Some(HEIGHT + 4), None, None] {
            let done;
            (held, done) = step(held, &other, MAX_BLOCKS).await;
            let refused = done.unwrap_err();
            assert!(
                matches!(refused.cause, SyncCause::Wallet(WalletError::Conflict)),
                "{refused:?}"
            );
            assert_eq!(refused.rewound_to, rewound_to);
            assert_eq!(held.base().unwrap(), HEIGHT + 4);
            assert_eq!(held.detected_since(0).unwrap(), []);
        }

        let (_tmp, _dir, new) = wallet();
        let (new, done) = step(new, &other, MAX_BLOCKS).await;
        assert!(done.unwrap().at_tip);
        let found = Detected {
            txid: [0xee; 32],
            height: at,
        };
        assert_eq!(new.detected_since(0).unwrap(), [found]);
    }
}

#[tokio::test]
async fn a_state_of_another_height_ends_the_step() {
    let (_tmp, _dir, mut wallet) = wallet();
    let (chain, _) = long_chain(5);
    let mut held = chain.clone();
    held.0.truncate(3);
    scan(&mut wallet, &held);
    let before = says(&wallet);
    let mut feed = Feed::of(&chain);
    feed.state = Some(chain.state_at(HEIGHT + 1));
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::ChainState(at)) if at == HEIGHT + 2),
        "{refused:?}"
    );
    assert_eq!(says(&wallet), before);
}

#[tokio::test]
async fn an_answer_without_blocks_below_the_tip_is_an_error() {
    let (_tmp, _dir, wallet) = wallet();
    let mut feed = Feed::of(&long_chain(5).0);
    feed.blocks = Some(Ok(Vec::new()));
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(&refused.cause, SyncCause::Refused(error) if error.flaw == Flaw::Empty),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_answer_that_ends_early_is_progress() {
    let (_tmp, _dir, wallet) = wallet();
    let (chain, _) = long_chain(5);
    let mut feed = Feed::of(&chain);
    feed.blocks = Some(Ok(chain.0[..2].to_vec()));
    let (wallet, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let done = done.unwrap();
    assert_eq!(done.scanned, Some(HEIGHT..=HEIGHT + 1));
    assert!(!done.at_tip);
    feed.blocks = None;
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    assert_eq!(done.unwrap().scanned, Some(HEIGHT + 2..=HEIGHT + 4));
}

/// The caller halves the size after an answer over the limit and doubles it after a scan.
#[tokio::test]
async fn a_range_over_the_byte_limit_is_scanned_in_smaller_steps() {
    let (chain, _) = long_chain(40);
    let bytes = |blocks: &[_]| -> usize { blocks.iter().map(prost::Message::encoded_len).sum() };
    let mut feed = Feed::of(&chain);
    feed.most_bytes = bytes(&chain.0[..12]);
    let (_tmp, _dir, mut wallet) = wallet();
    let mut size = MAX_BLOCKS;
    let mut sizes = Vec::new();
    while wallet.base().unwrap() < chain.last() {
        assert!(sizes.len() < 50, "{sizes:?}");
        let done;
        (wallet, done) = step(wallet, &feed, size).await;
        sizes.push(size);
        size = next_size(size, &done);
    }
    assert_eq!(sizes[..5], [99, 49, 24, 12, 24]);
    assert_eq!(says(&wallet).2.len(), 2);
}

#[test]
fn the_next_size_follows_what_the_step_did() {
    let ended = |cause| {
        Err(SyncError {
            rewound_to: None,
            cause,
        })
    };
    let scanned = |scanned| {
        Ok(Progress {
            scanned,
            rewound_to: None,
            at_tip: false,
        })
    };
    let too_much = ended(SyncCause::Blocks(SourceError::TooMuch));
    let late = ended(SyncCause::Blocks(SourceError::Deadline));
    let height = HEIGHT;
    let refused = |flaw| ended(SyncCause::Refused(BlockError { height, flaw }));
    for fewer in [&too_much, &late, &refused(Flaw::Bytes)] {
        for (size, next) in [(99, 49), (3, 1), (2, 1), (1, 1), (0, 1), (u32::MAX, 49)] {
            assert_eq!(next_size(size, fewer), next, "{size}");
        }
    }
    let some = scanned(Some(1..=2));
    for (size, next) in [(0, 2), (1, 2), (49, 98), (50, 99), (99, 99), (u32::MAX, 99)] {
        assert_eq!(next_size(size, &some), next, "{size}");
    }
    // What says nothing about the size does not change it.
    for same in [
        scanned(None),
        ended(SyncCause::Source(SourceError::Deadline)),
        ended(SyncCause::Blocks(SourceError::Unavailable)),
        refused(Flaw::Count),
        ended(SyncCause::Ended),
    ] {
        assert_eq!(next_size(25, &same), 25, "{same:?}");
    }
}

/// An account is read with its own key and found from its own birthday on.
#[tokio::test]
async fn two_accounts_are_scanned_from_the_lower_birthday() {
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    let (to_first, to_second) = (pay(1), pay(2));
    let chain = blocks(HEIGHT, &[&[&to_first], &[], &[&to_second], &[&pay(9)]]);
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    let before = chain.state_at(HEIGHT + 1).to_chain_state().unwrap();
    let later = zcash_client_backend::data_api::AccountBirthday::from_parts(before, None);
    wallet.import(1, &key(2), &later).unwrap();
    let (wallet, done) = step(wallet, &Feed::of(&chain), MAX_BLOCKS).await;
    assert_eq!(done.unwrap().scanned, Some(HEIGHT..=HEIGHT + 3));
    assert_eq!(wallet.birthday(0).unwrap(), Some(HEIGHT));
    assert_eq!(wallet.birthday(1).unwrap(), Some(HEIGHT + 2));
    let expected = [
        detected(&to_first, HEIGHT),
        detected(&to_second, HEIGHT + 2),
    ];
    assert_eq!(wallet.detected_since(0).unwrap(), expected);
    for (account, seed) in [(0, 1), (1, 2)] {
        let held = wallet.viewing_key(account).unwrap().unwrap();
        assert_eq!(held.address(0).unwrap(), key(seed).address(0).unwrap());
    }
}

#[tokio::test]
async fn a_wallet_without_an_account_has_nothing_to_scan_for() {
    let (_tmp, dir) = data_dir();
    let wallet = Wallet::open(&dir).unwrap();
    let feed = Feed::of(&blocks(HEIGHT, &[&[]]));
    let (_, done) = step(wallet, &feed, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::NoAccount)),
        "{refused:?}"
    );
    assert_eq!(feed.asked(), []);
}

/// An account imported below blocks that are stored already sends the scan back over them. When
/// they were replaced meanwhile, the wallet stops at the first replaced block, or cannot be taken
/// back below it because of the blocks stored far above.
#[tokio::test]
async fn an_import_below_replaced_blocks_stops_the_wallet() {
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    let contents: Vec<Transactions> = vec![&[]; 250];
    let chain = blocks(HEIGHT, &contents);
    let later = HEIGHT + 5;
    let before = chain.state_at(later - 1).to_chain_state().unwrap();
    let born = zcash_client_backend::data_api::AccountBirthday::from_parts(before, None);
    wallet.import(0, &key(1), &born).unwrap();
    scan(&mut wallet, &chain);
    // The import itself takes back about 100 blocks and leaves the others.
    wallet.import(1, &key(2), &birthday(HEIGHT)).unwrap();

    let other = Feed::of(&chain.fork(1, later + 1, &contents[6..]));
    let (wallet, done) = step(wallet, &other, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::HashDifference(at)) if at == later + 1),
        "{refused:?}"
    );

    // Two of the stored blocks are scanned again before they are replaced.
    let (wallet, done) = step(wallet, &Feed::of(&chain), 8).await;
    assert_eq!(done.unwrap().scanned, Some(HEIGHT..=later + 2));
    let before = says(&wallet);
    let (wallet, done) = step(wallet, &other, MAX_BLOCKS).await;
    let refused = done.unwrap_err();
    assert!(
        matches!(refused.cause, SyncCause::Wallet(WalletError::Rewind(at)) if at == later),
        "{refused:?}"
    );
    assert_eq!(says(&wallet), before);
}
