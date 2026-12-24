//! What the wallet keeps of the chain, and how it goes on, goes back and refuses another chain.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use pay_core::datadir::DataDir;
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use support::{
    birthday, block_hash, blocks, data_dir, key, key_text, memo, next, scan, transaction, Blocks,
    Pool, TestTransaction, Transfer, HEIGHT,
};
use zcash_client_backend::data_api::{AccountBirthday, AccountPurpose, WalletWrite};
use zcash_client_sqlite::{util::SystemClock, WalletDb};
use zcash_keys::keys::UnifiedFullViewingKey;
use zcash_protocol::consensus::{NetworkUpgrade, Parameters, TEST_NETWORK};
use zcash_watch::{
    check, AccountKeys, Detected, Flaw, Wallet, WalletError, WalletScan, MAX_REWIND, WALLET_FILE,
};

fn pay(seed: u8) -> TestTransaction {
    let to = Transfer {
        owner: seed,
        sender: None,
        receiver: key(seed).address(0).unwrap().receiver,
        value_zat: 1_000,
        memo: memo("test"),
    };
    transaction(Pool::Paid, &[to])
}

/// A wallet with account 0, scanned from [`HEIGHT`] on.
fn wallet() -> (tempfile::TempDir, Arc<DataDir>, Wallet) {
    let (tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    (tmp, dir, wallet)
}

/// The birthday of an account at `height` of this chain.
fn born(chain: &Blocks, height: u32) -> AccountBirthday {
    let before = chain.state_at(height - 1).to_chain_state().unwrap();
    AccountBirthday::from_parts(before, None)
}

fn detected(transaction: &TestTransaction, height: u32) -> Detected {
    Detected {
        txid: transaction.txid,
        height,
    }
}

#[test]
fn the_hash_of_a_scanned_block_is_kept_as_the_block_gives_it() {
    let (_tmp, _dir, mut wallet) = wallet();
    assert_eq!(wallet.base().unwrap(), HEIGHT - 1);
    // The wallet library keeps no hash of the block before the first.
    assert_eq!(wallet.hash_at(HEIGHT - 1).unwrap(), None);
    scan(&mut wallet, &blocks(HEIGHT, &[&[], &[]]));
    assert_eq!(wallet.base().unwrap(), HEIGHT + 1);
    for height in [HEIGHT, HEIGHT + 1] {
        assert_eq!(wallet.hash_at(height).unwrap(), Some(block_hash(0, height)));
    }
    assert_eq!(wallet.hash_at(HEIGHT + 2).unwrap(), None);
}

#[test]
fn each_account_has_the_birthday_it_was_imported_with() {
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    assert!(matches!(wallet.base(), Err(WalletError::NoAccount)));
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    wallet.import(1, &key(2), &birthday(HEIGHT - 7)).unwrap();
    assert_eq!(wallet.birthday(0).unwrap(), Some(HEIGHT));
    assert_eq!(wallet.birthday(1).unwrap(), Some(HEIGHT - 7));
    assert_eq!(wallet.birthday(2).unwrap(), None);
    // Both are scanned from the lower one.
    assert_eq!(wallet.base().unwrap(), HEIGHT - 8);
    assert!(wallet.viewing_key(1).unwrap().is_some());
}

#[test]
fn a_state_of_another_height_or_network_is_refused() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[], &[], &[]]);
    let two = next(&mut wallet, &chain, 2);
    wallet.scan(&two).unwrap();
    for height in [HEIGHT, HEIGHT + 2] {
        let refused = wallet.prior(&chain.state_at(height)).unwrap_err();
        assert!(matches!(refused, WalletError::ChainState(at) if at == HEIGHT + 1));
    }
    let mut state = chain.state_at(HEIGHT + 1);
    state.network = "main".to_owned();
    assert!(wallet.prior(&state).is_err());
}

#[test]
fn a_state_with_another_hash_is_a_hash_difference() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[], &[]]);
    scan(&mut wallet, &chain);
    let other = chain.fork(1, HEIGHT + 1, &[&[]]);
    let refused = wallet.prior(&other.state_at(HEIGHT + 1)).unwrap_err();
    assert!(matches!(refused, WalletError::HashDifference(at) if at == HEIGHT + 1));
    assert!(wallet.prior(&chain.state_at(HEIGHT + 1)).is_ok());
}

/// The hash is right and the trees are not those of the blocks that were scanned.
#[test]
fn a_state_with_other_note_trees_is_refused() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[&pay(1)], &[]]);
    scan(&mut wallet, &chain);
    let right = chain.state_at(HEIGHT + 1);
    let of_the_same_size = blocks(HEIGHT, &[&[&pay(1)], &[]]).state_at(HEIGHT + 1);
    let mut empty = right.clone();
    empty.ironwood_tree = String::new();
    let mut in_the_other_pool = right.clone();
    in_the_other_pool.orchard_tree = right.ironwood_tree.clone();
    for wrong in [of_the_same_size, empty, in_the_other_pool] {
        assert_eq!(wrong.hash, right.hash);
        let refused = wallet.prior(&wrong).unwrap_err();
        assert!(matches!(refused, WalletError::NoteTree(at) if at == HEIGHT + 1));
    }
    assert!(wallet.prior(&right).is_ok());
}

/// Each of the three trees is compared: a state where only that one differs is refused.
#[test]
fn a_state_with_one_other_note_tree_is_refused() {
    let (_tmp, _dir, mut wallet) = wallet();
    let older = transaction(
        Pool::Older,
        &[Transfer {
            owner: 1,
            sender: None,
            receiver: key(1).address(0).unwrap().receiver,
            value_zat: 1_000,
            memo: memo("test"),
        }],
    );
    let chain = blocks(HEIGHT, &[&[&pay(1), &older], &[]]);
    scan(&mut wallet, &chain);
    let right = chain.state_at(HEIGHT + 1);
    let other = blocks(HEIGHT, &[&[&pay(1)]]).state_at(HEIGHT).ironwood_tree;
    let mut sapling = right.clone();
    sapling.sapling_tree = other.clone();
    let mut orchard = right.clone();
    orchard.orchard_tree = other.clone();
    let mut ironwood = right.clone();
    ironwood.ironwood_tree = other;
    for (tree, wrong) in [
        ("sapling", sapling),
        ("orchard", orchard),
        ("ironwood", ironwood),
    ] {
        let refused = wallet.prior(&wrong);
        assert!(
            matches!(refused, Err(WalletError::NoteTree(at)) if at == HEIGHT + 1),
            "{tree}: {refused:?}"
        );
    }
    assert!(wallet.prior(&right).is_ok());
}

/// Before the first scan the wallet library shows no hash of the block before the birthday, so
/// another hash is told by the block that has to follow it.
#[test]
fn the_first_block_has_to_follow_the_state_the_first_scan_goes_on_from() {
    let chain = blocks(HEIGHT, &[&[&pay(1)], &[&pay(1)]]);
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    let start = born(&chain, HEIGHT + 1);
    wallet.import(0, &key(1), &start).unwrap();
    let mut other_hash = chain.state_at(HEIGHT);
    other_hash.hash = blocks(HEIGHT, &[]).state_at(HEIGHT + 1).hash;
    let prior = wallet.prior(&other_hash).unwrap();
    let first = vec![chain.0[1].clone()];
    let refusal = check(HEIGHT + 1..=HEIGHT + 1, &prior, first).unwrap_err();
    assert_eq!(refusal.flaw, Flaw::Link);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));
    let found = wallet.detected_since(0).unwrap();
    assert_eq!(found.len(), 1);
}

/// The first scan goes on from trees of the sizes the account was imported with, in this process
/// and after the file was opened again.
#[test]
fn a_first_state_with_other_tree_sizes_than_the_birthday_is_refused() {
    let chain = blocks(HEIGHT, &[&[&pay(1)], &[&pay(1)]]);
    let right = chain.state_at(HEIGHT);
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet
        .import(0, &key(1), &born(&chain, HEIGHT + 1))
        .unwrap();
    for _ in 0..2 {
        let mut wrong = [right.clone(), right.clone(), right.clone()];
        wrong[0].sapling_tree = right.ironwood_tree.clone();
        wrong[1].orchard_tree = right.ironwood_tree.clone();
        wrong[2].ironwood_tree = String::new();
        for state in wrong {
            let refused = wallet.prior(&state);
            assert!(
                matches!(refused, Err(WalletError::FirstState(at)) if at == HEIGHT),
                "{refused:?}"
            );
        }
        wallet.prior(&right).unwrap();
        drop(wallet);
        wallet = Wallet::open(&dir).unwrap();
    }
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));
}

/// With several accounts the first state is the one of the lowest birthday, whichever was imported
/// first.
#[test]
fn the_first_state_is_compared_with_the_lowest_birthday() {
    let chain = blocks(HEIGHT, &[&[&pay(1)], &[&pay(1)], &[&pay(1)]]);
    for heights in [[HEIGHT + 1, HEIGHT + 2], [HEIGHT + 2, HEIGHT + 1]] {
        let (_tmp, dir) = data_dir();
        let mut wallet = Wallet::open(&dir).unwrap();
        for (account, seed, height) in [(0, 1, heights[0]), (1, 2, heights[1])] {
            wallet
                .import(account, &key(seed), &born(&chain, height))
                .unwrap();
        }
        let mut of_the_later = chain.state_at(HEIGHT);
        of_the_later.ironwood_tree = chain.state_at(HEIGHT + 1).ironwood_tree;
        let refused = wallet.prior(&of_the_later);
        assert!(
            matches!(refused, Err(WalletError::FirstState(at)) if at == HEIGHT),
            "{refused:?}"
        );
        scan(&mut wallet, &chain);
        assert_eq!(wallet.base().unwrap(), chain.last());
    }
}

/// Checked blocks belong to the place they were checked for.
#[test]
fn blocks_that_were_scanned_are_not_scanned_again() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[], &[], &[]]);
    let one = next(&mut wallet, &chain, 1);
    wallet.scan(&one).unwrap();
    let two = next(&mut wallet, &chain, 1);
    assert!(matches!(
        wallet.scan(&one),
        Err(WalletError::NotNext(at)) if at == HEIGHT
    ));
    wallet.scan(&two).unwrap();
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 2));
}

/// Checked blocks belong to the chain they were checked for: the wallet may hold another block at
/// the same height by the time they are scanned.
#[test]
fn blocks_checked_for_a_replaced_block_are_not_scanned() {
    let (_tmp, _dir, mut wallet) = wallet();
    let chain = blocks(HEIGHT, &[&[], &[], &[], &[]]);
    let two = next(&mut wallet, &chain, 2);
    wallet.scan(&two).unwrap();
    let last = next(&mut wallet, &chain, 2);
    wallet.rewind(HEIGHT).unwrap();
    let other = chain.fork(1, HEIGHT + 1, &[&[], &[]]);
    let one = next(&mut wallet, &other, 1);
    wallet.scan(&one).unwrap();
    let refused = wallet.scan(&last);
    assert!(
        matches!(refused, Err(WalletError::HashDifference(at)) if at == HEIGHT + 1),
        "{refused:?}"
    );
    scan(&mut wallet, &other);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 2));
}

#[test]
fn a_rewind_takes_back_what_is_above_the_height() {
    let (_tmp, _dir, mut wallet) = wallet();
    let (kept, lost) = (pay(1), pay(1));
    let chain = blocks(HEIGHT, &[&[&kept], &[], &[&lost]]);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.detected_since(0).unwrap().len(), 2);
    assert_eq!(wallet.rewind(HEIGHT + 1).unwrap(), HEIGHT + 1);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));
    assert_eq!(wallet.hash_at(HEIGHT + 2).unwrap(), None);
    assert_eq!(wallet.detected_since(0).unwrap(), [detected(&kept, HEIGHT)]);
    // The state it goes on from is the one it had there.
    scan(&mut wallet, &chain);
    let both = [detected(&kept, HEIGHT), detected(&lost, HEIGHT + 2)];
    assert_eq!(wallet.detected_since(0).unwrap(), both);
}

/// A height that was not scanned is no height to go back to.
#[test]
fn a_rewind_to_a_block_the_wallet_did_not_scan_is_refused() {
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &blocks(HEIGHT, &[&[], &[]]));
    for to in [0, HEIGHT - 1, HEIGHT + 2] {
        let refused = wallet.rewind(to).unwrap_err();
        assert!(matches!(refused, WalletError::Rewind(at) if at == to));
        assert_eq!(wallet.fully_scanned().unwrap(), Some(HEIGHT + 1));
    }
    assert_eq!(wallet.rewind(HEIGHT + 1).unwrap(), HEIGHT + 1);
}

/// A transaction is on a chain once: one the wallet lists already is not taken from a later block.
#[test]
fn a_block_that_repeats_a_listed_transaction_is_refused() {
    let (paid, stranger) = (pay(1), pay(9));
    let each = [&stranger];
    let to_first = [&paid];
    let mut contents: Vec<&[&TestTransaction]> = vec![&each; 260];
    contents[1] = &to_first;
    let chain = blocks(HEIGHT, &contents).apart();
    for above in [250, 120, 1] {
        let (_tmp, _dir, mut wallet) = wallet();
        let mut held = chain.clone();
        held.0.truncate(usize::try_from(above).unwrap() + 1);
        scan(&mut wallet, &held);
        let base = wallet.base().unwrap();
        let repeated = held.fork(1, base + 1, &[&[], &[&paid], &[]]);
        let blocks = next(&mut wallet, &repeated, 3);
        let refused = wallet.scan(&blocks);
        assert!(
            matches!(refused, Err(WalletError::Repeated(at)) if at == base + 2),
            "{above}: {refused:?}"
        );
        assert_eq!(wallet.base().unwrap(), base);
        scan(&mut wallet, &chain);
        assert_eq!(wallet.base().unwrap(), chain.last());
        let found = wallet.detected_since(0).unwrap();
        assert_eq!(found, [detected(&paid, HEIGHT + 1)]);
    }
}

/// An account imported lower sends the scan back over blocks that are stored already, so the wallet
/// can list a transaction above the block the scan goes on from. A block that has it at another
/// height is refused there too.
#[test]
fn a_block_that_moves_a_transaction_listed_above_the_base_is_refused() {
    let paid = pay(1);
    let to_first = [&paid];
    let with_payment_at = |at: usize| {
        let mut contents: Vec<&[&TestTransaction]> = vec![&[]; 400];
        contents[at] = &to_first;
        blocks(HEIGHT, &contents)
    };
    let chain = with_payment_at(150);
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    let start = born(&chain, HEIGHT + 120);
    wallet.import(0, &key(1), &start).unwrap();
    scan(&mut wallet, &chain);
    wallet.import(1, &key(2), &birthday(HEIGHT)).unwrap();
    let listed = [detected(&paid, HEIGHT + 150)];
    assert_eq!(wallet.detected_since(0).unwrap(), listed);

    // The hashes are the same.
    let moved = with_payment_at(130);
    let first = next(&mut wallet, &moved, 99);
    wallet.scan(&first).unwrap();
    let base = wallet.base().unwrap();
    assert_eq!(base, HEIGHT + 98);
    let second = next(&mut wallet, &moved, 99);
    let refused = wallet.scan(&second);
    assert!(
        matches!(refused, Err(WalletError::Repeated(at)) if at == HEIGHT + 130),
        "{refused:?}"
    );
    assert_eq!(wallet.base().unwrap(), base);
    assert_eq!(wallet.detected_since(0).unwrap(), listed);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.detected_since(0).unwrap(), listed);
}

/// An account can start at the first height the wallet library scans. The library has no chain height
/// then, and the first scan goes on all the same.
#[test]
fn the_first_blocks_of_the_pool_are_scanned() {
    let first = TEST_NETWORK
        .activation_height(NetworkUpgrade::Sapling)
        .unwrap();
    let first = u32::from(first);
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(first)).unwrap();
    let chain = blocks(first, &[&[&pay(9)], &[]]);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
}

/// A listed transaction at the height it is listed at is met again when an account is imported
/// lower, and is no repeat.
#[test]
fn known_payments_are_scanned_again_after_a_lower_import() {
    let (to_first, to_second, stranger) = (pay(1), pay(2), pay(9));
    let each = [&stranger];
    let (first, second) = ([&to_first], [&to_second]);
    let mut contents: Vec<&[&TestTransaction]> = vec![&each; 260];
    contents[60] = &first;
    contents[20] = &second;
    let chain = blocks(HEIGHT, &contents).apart();
    let mut held = chain.clone();
    held.0.truncate(241);
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    let (later, lower) = (born(&chain, HEIGHT + 50), born(&chain, HEIGHT + 10));
    wallet.import(0, &key(1), &later).unwrap();
    scan(&mut wallet, &held);
    wallet.import(1, &key(2), &lower).unwrap();
    assert_eq!(wallet.base().unwrap(), HEIGHT + 9);
    let known = detected(&to_first, HEIGHT + 60);
    assert_eq!(wallet.detected_since(0).unwrap(), [known]);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.base().unwrap(), chain.last());
    let found = [detected(&to_second, HEIGHT + 20), known];
    assert_eq!(wallet.detected_since(0).unwrap(), found);
}

/// The bound is the same whether the blocks changed a note tree or not.
#[test]
fn a_rewind_reaches_99_blocks() {
    let to_a_stranger = pay(9);
    rewinds_99_blocks(&[]);
    rewinds_99_blocks(&[&to_a_stranger]);
}

fn rewinds_99_blocks(each: &[&TestTransaction]) {
    let paid: Vec<TestTransaction> = (0..3).map(|_| pay(1)).collect();
    let mut contents = vec![each; 250];
    let (first, second, third) = ([&paid[0]], [&paid[1]], [&paid[2]]);
    contents[0] = &first;
    contents[150] = &second;
    contents[249] = &third;
    let chain = blocks(HEIGHT, &contents).apart();
    let last = chain.last();
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let before = wallet.detected_since(0).unwrap();
    assert_eq!(before.len(), 3);

    let refused = wallet.rewind(last - MAX_REWIND - 1);
    assert!(
        matches!(refused, Err(WalletError::Rewind(_))),
        "{refused:?}"
    );
    assert_eq!(wallet.fully_scanned().unwrap(), Some(last));
    assert_eq!(wallet.detected_since(0).unwrap(), before);

    let to = last - MAX_REWIND;
    assert_eq!(wallet.rewind(to).unwrap(), to);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(to));
    assert_eq!(wallet.detected_since(0).unwrap(), before[..2]);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.detected_since(0).unwrap(), before);
}

/// The library keeps what it needs for a rewind for about 100 blocks, and a rewind of 99 uses
/// nearly all of it. A second one is refused, and the wallet goes on from where it is.
#[test]
fn a_second_rewind_below_the_kept_blocks_changes_nothing() {
    let (paid, stranger) = (pay(1), pay(9));
    let each = [&stranger];
    let to_first = [&paid];
    let mut contents: Vec<&[&TestTransaction]> = vec![&each; 250];
    contents[0] = &to_first;
    let chain = blocks(HEIGHT, &contents).apart();
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let reached = chain.last() - MAX_REWIND;
    assert_eq!(wallet.rewind(reached).unwrap(), reached);
    let found = [detected(&paid, HEIGHT)];
    for to in [reached - MAX_REWIND, reached - 50, reached - 10] {
        let refused = wallet.rewind(to);
        assert!(
            matches!(refused, Err(WalletError::Rewind(at)) if at == to),
            "{refused:?}"
        );
        assert_eq!(wallet.fully_scanned().unwrap(), Some(reached));
        assert_eq!(wallet.detected_since(0).unwrap(), found);
    }
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
    assert_eq!(wallet.detected_since(0).unwrap(), found);
}

/// The same where the wallet was paid nothing: the wallet library itself would go back to such a
/// height, without the note trees the wallet had there.
#[test]
fn a_second_rewind_of_a_wallet_without_a_payment_changes_nothing() {
    let each = [&pay(9)];
    let contents: Vec<&[&TestTransaction]> = vec![&each; 250];
    let chain = blocks(HEIGHT, &contents).apart();
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let reached = chain.last() - MAX_REWIND;
    assert_eq!(wallet.rewind(reached).unwrap(), reached);
    for to in [reached - MAX_REWIND, reached - 50, reached - 10] {
        let refused = wallet.rewind(to);
        assert!(
            matches!(refused, Err(WalletError::Rewind(at)) if at == to),
            "{refused:?}"
        );
        assert_eq!(wallet.fully_scanned().unwrap(), Some(reached));
    }
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
}

/// After a lower import the wallet can hold the note trees before a birthday and not the block. That
/// height is no height to go back to: the wallet library would end at a lower block.
#[test]
fn a_rewind_to_note_trees_without_their_block_changes_nothing() {
    let each = [&pay(9)];
    let contents: Vec<&[&TestTransaction]> = vec![&each; 201];
    let chain = blocks(HEIGHT, &contents).apart();
    let upto = |last: u32| {
        let mut held = chain.clone();
        held.0.retain(|block| block.height <= u64::from(last));
        held
    };
    let to = HEIGHT + 100;
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &born(&chain, to + 1)).unwrap();
    scan(&mut wallet, &chain);
    wallet.import(1, &key(2), &born(&chain, to - 20)).unwrap();
    scan(&mut wallet, &upto(to - 11));
    assert_eq!(wallet.hash_at(to).unwrap(), None);
    assert!(wallet.hash_at(to + 1).unwrap().is_some());
    let refused = wallet.rewind(to);
    assert!(
        matches!(refused, Err(WalletError::Rewind(at)) if at == to),
        "{refused:?}"
    );
    assert_eq!(wallet.fully_scanned().unwrap(), Some(to - 11));
    assert!(wallet.hash_at(to + 1).unwrap().is_some());
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
}

/// The state before a birthday is compared with the block the wallet holds there: its hash, the
/// sizes of the three note trees, and their roots as long as the wallet library keeps them.
#[test]
fn an_import_that_differs_from_a_held_block_is_refused() {
    let each = [&pay(9)];
    let contents: Vec<&[&TestTransaction]> = vec![&each; 130];
    let chain = blocks(HEIGHT, &contents).apart();
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    // The roots at the first height are not kept any more.
    let (low, high) = (HEIGHT + 9, HEIGHT + 99);
    let mut wrong = Vec::new();
    for at in [low, high] {
        let fork = chain.fork(1, at, &[&each]).apart();
        wrong.push(("hash", at, fork.state_at(at)));
        let (right, less) = (chain.state_at(at), chain.state_at(at - 1));
        let mut sapling = right.clone();
        sapling.sapling_tree = less.ironwood_tree.clone();
        let mut orchard = right.clone();
        orchard.orchard_tree = less.ironwood_tree.clone();
        let mut ironwood = right;
        ironwood.ironwood_tree = less.ironwood_tree;
        wrong.push(("sapling", at, sapling));
        wrong.push(("orchard", at, orchard));
        wrong.push(("ironwood", at, ironwood));
    }
    let mut of_the_same_size = chain.state_at(high);
    let to_another = [&pay(8)];
    let contents: Vec<&[&TestTransaction]> = vec![&to_another; 130];
    of_the_same_size.ironwood_tree = blocks(HEIGHT, &contents).state_at(high).ironwood_tree;
    wrong.push(("roots", high, of_the_same_size));
    for (what, at, state) in wrong {
        let start = AccountBirthday::from_parts(state.to_chain_state().unwrap(), None);
        let refused = wallet.import(1, &key(2), &start);
        let expected = match &refused {
            Err(WalletError::HashDifference(height)) => what == "hash" && *height == at,
            Err(WalletError::NoteTree(height)) => what != "hash" && *height == at,
            _ => false,
        };
        assert!(expected, "{what} {at}: {refused:?}");
        assert_eq!(wallet.birthday(1).unwrap(), None);
        assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
    }
    let start = born(&chain, low + 1);
    wallet.import(1, &key(2), &start).unwrap();
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
}

/// The older trees are compared as the payment tree is. Each state here differs in one thing: in
/// the size of one tree at a block whose roots are not kept any more, or in the root of one tree of
/// the same size.
#[test]
fn an_import_with_one_other_older_tree_is_refused() {
    let older = transaction(
        Pool::Older,
        &[Transfer {
            owner: 9,
            sender: None,
            receiver: key(9).address(0).unwrap().receiver,
            value_zat: 1_000,
            memo: memo("test"),
        }],
    );
    let each = [&older];
    let contents: Vec<&[&TestTransaction]> = vec![&each; 130];
    let bare = blocks(HEIGHT, &contents).apart();
    let chain = bare.clone().with_oldest(1);
    let (_tmp, _dir, mut wallet) = wallet();
    scan(&mut wallet, &chain);
    let (low, high) = (HEIGHT + 9, HEIGHT + 99);

    let less = chain.state_at(low - 1);
    let mut sapling_size = chain.state_at(low);
    sapling_size.sapling_tree = less.sapling_tree;
    let mut orchard_size = chain.state_at(low);
    orchard_size.orchard_tree = less.orchard_tree;
    let mut sapling_root = chain.state_at(high);
    sapling_root.sapling_tree = bare.with_oldest(2).state_at(high).sapling_tree;
    for (what, at, state) in [
        ("sapling size", low, sapling_size),
        ("orchard size", low, orchard_size),
        ("sapling root", high, sapling_root),
    ] {
        let start = AccountBirthday::from_parts(state.to_chain_state().unwrap(), None);
        let refused = wallet.import(1, &key(2), &start);
        assert!(
            matches!(refused, Err(WalletError::NoteTree(height)) if height == at),
            "{what}: {refused:?}"
        );
    }
    // The states without a difference are taken.
    for (account, seed, at) in [(1, 2, high), (2, 3, low)] {
        let start = born(&chain, at + 1);
        wallet.import(account, &key(seed), &start).unwrap();
    }
}

/// Only blocks that do not agree with what the wallet keeps are a conflict. A database that another
/// connection holds is not: the same blocks are scanned when it is free again.
#[test]
fn a_database_that_is_held_is_not_a_conflict() {
    let chain = blocks(HEIGHT, &[&[&pay(1)], &[&pay(1)]]).apart();
    let (_tmp, dir, mut wallet) = wallet();
    let next = next(&mut wallet, &chain, 1);
    let holder = rusqlite::Connection::open(dir.file(WALLET_FILE).unwrap()).unwrap();
    holder.execute_batch("BEGIN IMMEDIATE").unwrap();
    let refused = wallet.scan(&next);
    assert!(
        matches!(refused, Err(WalletError::Library("scan"))),
        "{refused:?}"
    );
    assert_eq!(wallet.fully_scanned().unwrap(), None);
    holder.execute_batch("ROLLBACK").unwrap();
    scan(&mut wallet, &chain);
    assert_eq!(wallet.fully_scanned().unwrap(), Some(chain.last()));
}

/// Two accounts of one birthday start from the same state, so the second is refused when its sizes
/// are others, before the first scan and after it.
#[test]
fn accounts_of_one_birthday_have_the_same_tree_sizes() {
    let each = [&pay(9)];
    let contents: Vec<&[&TestTransaction]> = vec![&each; 40];
    let chain = blocks(HEIGHT, &contents).apart();
    let other = chain.fork(1, HEIGHT + 2, &[&[]]);
    for scanned in [0, 21] {
        let (_tmp, dir) = data_dir();
        let mut wallet = Wallet::open(&dir).unwrap();
        let (right, wrong) = (born(&chain, HEIGHT + 3), born(&other, HEIGHT + 3));
        wallet.import(0, &key(1), &right).unwrap();
        if scanned > 0 {
            let mut held = chain.clone();
            held.0.truncate(scanned);
            scan(&mut wallet, &held);
        }
        let before = wallet.base().unwrap();
        let refused = wallet.import(1, &key(2), &wrong);
        assert!(
            matches!(refused, Err(WalletError::FirstState(at)) if at == HEIGHT + 2),
            "{refused:?}"
        );
        assert_eq!(wallet.birthday(1).unwrap(), None);
        assert_eq!(wallet.base().unwrap(), before);
        wallet.import(1, &key(2), &right).unwrap();
        scan(&mut wallet, &chain);
        assert_eq!(wallet.base().unwrap(), chain.last());
    }
}

/// An account that was put into the file without the sizes agrees with no first state.
#[test]
fn an_account_without_tree_sizes_is_not_scanned_for() {
    let (_tmp, dir) = data_dir();
    drop(Wallet::open(&dir).unwrap());
    let file = dir.file(zcash_watch::WALLET_FILE).unwrap();
    let rng = UnwrapErr(SysRng);
    let mut library = WalletDb::for_path(file, TEST_NETWORK, SystemClock, rng).unwrap();
    let viewing = UnifiedFullViewingKey::decode(&TEST_NETWORK, &key_text(1)).unwrap();
    let purpose = AccountPurpose::ViewOnly;
    library
        .import_account_ufvk("account-0", &viewing, &birthday(HEIGHT), purpose, None)
        .unwrap();
    drop(library);
    let mut wallet = Wallet::open(&dir).unwrap();
    assert_eq!(wallet.birthday(0).unwrap(), Some(HEIGHT));
    let state = blocks(HEIGHT, &[&[]]).state_at(HEIGHT - 1);
    let refused = wallet.prior(&state);
    assert!(
        matches!(refused, Err(WalletError::FirstState(at)) if at == HEIGHT - 1),
        "{refused:?}"
    );
}

/// The sizes an account was imported with count for the first scan only. A wallet that scanned the
/// blocks before a later birthday goes on from its own trees.
#[test]
fn the_sizes_of_a_later_birthday_do_not_stop_a_scan() {
    let each = [&pay(9)];
    let contents: Vec<&[&TestTransaction]> = vec![&each; 20];
    let chain = blocks(HEIGHT, &contents).apart();
    let other = chain.fork(1, HEIGHT + 9, &[&[]]);
    let (_tmp, _dir, mut wallet) = wallet();
    let later = born(&other, HEIGHT + 10);
    wallet.import(1, &key(2), &later).unwrap();
    let mut held = chain.clone();
    held.0.truncate(10);
    scan(&mut wallet, &held);
    assert_eq!(wallet.base().unwrap(), HEIGHT + 9);
    scan(&mut wallet, &chain);
    assert_eq!(wallet.base().unwrap(), chain.last());
}

/// An account imported below blocks that are stored already sends the scan back over them. When
/// they were replaced meanwhile, the scan names the height and stores nothing.
#[test]
fn an_import_below_replaced_blocks_ends_in_a_hash_difference() {
    let mut contents: Vec<&[&TestTransaction]> = vec![&[]; 130];
    let paid = pay(1);
    let to_first = [&paid];
    contents[3] = &to_first;
    let chain = blocks(HEIGHT, &contents);
    let later = HEIGHT + 5;
    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &born(&chain, later)).unwrap();
    scan(&mut wallet, &chain);
    wallet.import(1, &key(2), &birthday(HEIGHT)).unwrap();
    let base = wallet.base().unwrap();
    let other = chain.fork(1, later + 1, &contents[6..]);
    let blocks = next(&mut wallet, &other, 99);
    let scanned = wallet.scan(&blocks);
    assert!(
        matches!(scanned, Err(WalletError::HashDifference(at)) if at == later + 1),
        "{scanned:?}"
    );
    assert_eq!(wallet.base().unwrap(), base);
}
