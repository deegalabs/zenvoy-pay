//! What `check` refuses: each test changes one thing in blocks that are taken without it.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::sync::OnceLock;

use prost::Message;
use support::{birthday, blocks, data_dir, key, memo, transaction, Blocks, Pool, Transfer, HEIGHT};
use zcash_client_backend::data_api::AccountBirthday;
use zcash_client_backend::proto::compact_formats::{
    ChainMetadata, CompactBlock, CompactOrchardAction, CompactSaplingOutput, CompactSaplingSpend,
    CompactTx, CompactTxIn,
};
use zcash_watch::{check, BlockError, CheckedBlocks, Flaw, Prior, Wallet, MAX_BLOCKS, MAX_BYTES};

/// What a new wallet with one account goes on from.
fn prior() -> &'static Prior {
    static PRIOR: OnceLock<Prior> = OnceLock::new();
    PRIOR.get_or_init(|| {
        let (_tmp, dir) = data_dir();
        let mut wallet = Wallet::open(&dir).unwrap();
        wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
        let before = blocks(HEIGHT, &[]).state_at(HEIGHT - 1);
        wallet.prior(&before).unwrap()
    })
}

/// Three blocks: the first pays in the pool of payments, the second in the older one, the third
/// has a Sapling spend and a Sapling output.
fn chain() -> Blocks {
    static CHAIN: OnceLock<Blocks> = OnceLock::new();
    CHAIN.get_or_init(made).clone()
}

fn made() -> Blocks {
    let pay = |pool| {
        let to = Transfer {
            owner: 1,
            sender: None,
            receiver: key(1).address(0).unwrap().receiver,
            value_zat: 1_000,
            memo: memo("test"),
        };
        transaction(pool, &[to])
    };
    let (paid, older) = (pay(Pool::Paid), pay(Pool::Older));
    blocks(HEIGHT, &[&[&paid], &[&older], &[]]).edited(HEIGHT + 2, |block| {
        block.vtx.push(CompactTx {
            index: 1,
            txid: vec![7; 32],
            spends: vec![CompactSaplingSpend { nf: vec![1; 32] }],
            outputs: vec![CompactSaplingOutput {
                cmu: vec![2; 32],
                ephemeral_key: vec![3; 32],
                ciphertext: vec![4; 52],
            }],
            ..Default::default()
        });
        sizes(block).sapling_commitment_tree_size += 1;
    })
}

fn sizes(block: &mut CompactBlock) -> &mut ChainMetadata {
    block.chain_metadata.as_mut().unwrap()
}

fn checked(raw: &Blocks) -> Result<CheckedBlocks, BlockError> {
    check(HEIGHT..=HEIGHT + 2, prior(), raw.0.clone())
}

/// The block at `height` is refused for `flaw` once `edit` changed it, and not before.
fn refused(height: u32, flaw: Flaw, edit: impl FnOnce(&mut CompactBlock)) {
    let chain = chain();
    assert_eq!(checked(&chain).unwrap().heights(), HEIGHT..=HEIGHT + 2);
    let refusal = checked(&chain.edited(height, edit)).err();
    assert_eq!(refusal, Some(BlockError { height, flaw }));
}

/// One of the actions of the block, in the pool of payments or in the older one.
fn action(block: &mut CompactBlock) -> &mut CompactOrchardAction {
    let transaction = &mut block.vtx[0];
    let actions = transaction
        .ironwood_actions
        .iter_mut()
        .chain(&mut transaction.actions);
    actions.last().unwrap()
}

/// Lengths that are not 32.
fn lengths() -> [usize; 3] {
    [0, 31, 33]
}

#[test]
fn blocks_that_follow_the_wallet_are_taken() {
    let taken = checked(&chain()).unwrap();
    assert_eq!(taken.heights(), HEIGHT..=HEIGHT + 2);
}

/// A server may stop early. What it gave is progress.
#[test]
fn an_answer_that_ends_early_is_taken_as_far_as_it_goes() {
    let mut chain = chain();
    chain.0.truncate(2);
    assert_eq!(checked(&chain).unwrap().heights(), HEIGHT..=HEIGHT + 1);
}

#[test]
fn an_answer_without_a_block_is_refused() {
    let refusal = checked(&Blocks(Vec::new())).unwrap_err();
    assert_eq!(refusal.flaw, Flaw::Empty);
}

#[test]
fn a_height_that_is_not_the_next_one_is_refused() {
    let first = u64::from(HEIGHT);
    for height in [
        0,
        first - 1,
        first,
        first + 2,
        u64::from(u32::MAX),
        first + (1 << 32),
        u64::MAX,
    ] {
        refused_height(1, height);
    }
    refused_height(0, first + 1);
    refused_height(0, first - 1);
}

fn refused_height(at: usize, height: u64) {
    let mut chain = chain();
    chain.0[at].height = height;
    let refusal = checked(&chain).unwrap_err();
    assert_eq!(refusal.flaw, Flaw::Height, "{at} {height}");
    assert_eq!(refusal.height, HEIGHT + u32::try_from(at).unwrap());
}

/// The blocks are the next ones of the wallet, and were not asked for.
#[test]
fn a_height_that_was_not_asked_is_refused() {
    let refusal = check(HEIGHT + 1..=HEIGHT + 3, prior(), chain().0).unwrap_err();
    assert_eq!(refusal.flaw, Flaw::Height);
}

#[test]
fn a_hash_of_another_length_is_refused() {
    for length in lengths() {
        refused(HEIGHT + 1, Flaw::HashLength, |b| b.hash.resize(length, 0));
    }
}

#[test]
fn a_previous_hash_of_another_length_is_refused() {
    for length in lengths() {
        refused(HEIGHT + 1, Flaw::PrevHashLength, |b| {
            b.prev_hash.resize(length, 0)
        });
    }
}

#[test]
fn a_block_that_does_not_follow_the_one_before_is_refused() {
    refused(HEIGHT + 1, Flaw::Link, |b| b.prev_hash[0] ^= 1);
    // The byte order of a printed hash is not the one of a block.
    refused(HEIGHT + 1, Flaw::Link, |b| b.prev_hash.reverse());
}

#[test]
fn a_first_block_that_does_not_follow_the_wallet_is_refused() {
    refused(HEIGHT, Flaw::Link, |b| b.prev_hash[31] ^= 1);
    refused(HEIGHT, Flaw::Link, |b| b.prev_hash.reverse());
}

#[test]
fn a_header_is_refused() {
    refused(HEIGHT + 1, Flaw::Header, |b| b.header = vec![0]);
}

#[test]
fn a_transaction_id_of_another_length_is_refused() {
    for length in lengths() {
        refused(HEIGHT, Flaw::TransactionId, |b| {
            b.vtx[0].txid.resize(length, 0)
        });
    }
}

#[test]
fn a_transaction_index_above_16_bits_is_refused() {
    for index in [1 << 16, u64::MAX] {
        refused(HEIGHT, Flaw::Index, |b| b.vtx[0].index = index);
    }
    let last = chain().edited(HEIGHT, |b| b.vtx[0].index = u64::from(u16::MAX));
    assert!(checked(&last).is_ok());
}

#[test]
fn a_nullifier_of_another_length_is_refused() {
    for length in lengths() {
        for height in [HEIGHT, HEIGHT + 1] {
            refused(height, Flaw::Nullifier, |b| {
                action(b).nullifier.resize(length, 0)
            });
        }
        refused(HEIGHT + 2, Flaw::Nullifier, |b| {
            b.vtx[0].spends[0].nf.resize(length, 0)
        });
    }
}

#[test]
fn a_note_commitment_of_another_length_is_refused() {
    for length in lengths() {
        for height in [HEIGHT, HEIGHT + 1] {
            refused(height, Flaw::Commitment, |b| {
                action(b).cmx.resize(length, 0)
            });
        }
        refused(HEIGHT + 2, Flaw::Commitment, |b| {
            b.vtx[0].outputs[0].cmu.resize(length, 0)
        });
    }
}

#[test]
fn an_ephemeral_key_of_another_length_is_refused() {
    for length in lengths() {
        for height in [HEIGHT, HEIGHT + 1] {
            refused(height, Flaw::EphemeralKey, |b| {
                action(b).ephemeral_key.resize(length, 0)
            });
        }
        refused(HEIGHT + 2, Flaw::EphemeralKey, |b| {
            b.vtx[0].outputs[0].ephemeral_key.resize(length, 0)
        });
    }
}

#[test]
fn a_ciphertext_of_another_length_is_refused() {
    for length in [0, 51, 53, 580] {
        for height in [HEIGHT, HEIGHT + 1] {
            refused(height, Flaw::Ciphertext, |b| {
                action(b).ciphertext.resize(length, 0)
            });
        }
        refused(HEIGHT + 2, Flaw::Ciphertext, |b| {
            b.vtx[0].outputs[0].ciphertext.resize(length, 0)
        });
    }
}

#[test]
fn a_block_without_tree_sizes_is_refused() {
    refused(HEIGHT + 2, Flaw::NoTreeSizes, |b| b.chain_metadata = None);
}

/// The size after a block is the size before it and the outputs of the block, in each pool.
#[test]
fn a_tree_size_that_is_not_the_sum_is_refused() {
    for height in [HEIGHT, HEIGHT + 1, HEIGHT + 2] {
        for change in [1, u32::MAX] {
            refused(height, Flaw::TreeSize, |b| {
                let size = &mut sizes(b).sapling_commitment_tree_size;
                *size = size.wrapping_add(change);
            });
            refused(height, Flaw::TreeSize, |b| {
                let size = &mut sizes(b).orchard_commitment_tree_size;
                *size = size.wrapping_add(change);
            });
            refused(height, Flaw::TreeSize, |b| {
                let size = &mut sizes(b).ironwood_commitment_tree_size;
                *size = size.wrapping_add(change);
            });
        }
    }
}

#[test]
fn more_blocks_than_were_asked_are_refused() {
    let refusal = check(HEIGHT..=HEIGHT + 1, prior(), chain().0).unwrap_err();
    assert_eq!(refusal.flaw, Flaw::Count);
}

/// The bound of one step holds whatever was asked.
#[test]
fn more_blocks_than_one_step_takes_are_refused() {
    let most = usize::try_from(MAX_BLOCKS).unwrap();
    let contents: Vec<&[&support::TestTransaction]> = vec![&[]; most + 1];
    let mut chain = blocks(HEIGHT, &contents);
    let asked = HEIGHT..=HEIGHT + MAX_BLOCKS;
    let refusal = check(asked.clone(), prior(), chain.0.clone()).unwrap_err();
    assert_eq!(refusal.flaw, Flaw::Count);
    chain.0.truncate(most);
    assert!(check(asked, prior(), chain.0).is_ok());
}

#[test]
fn more_bytes_than_one_step_takes_are_refused() {
    let bytes = |chain: &Blocks| chain.0.iter().map(Message::encoded_len).sum::<usize>();
    let filled = |length| {
        chain().edited(HEIGHT + 2, |block| {
            block.vtx[0].vin = vec![CompactTxIn {
                prevout_txid: vec![1; length],
                prevout_index: 0,
            }];
        })
    };
    // The length of the filling has as many bytes in both.
    let about = MAX_BYTES - 10_000;
    let exact = about + MAX_BYTES - bytes(&filled(about));
    let (most, more) = (filled(exact), filled(exact + 1));
    assert_eq!((bytes(&most), bytes(&more)), (MAX_BYTES, MAX_BYTES + 1));
    assert!(checked(&most).is_ok());
    assert_eq!(checked(&more).unwrap_err().flaw, Flaw::Bytes);
}

/// The sizes go on from the ones of the state, each from its own.
#[test]
fn the_tree_sizes_go_on_from_those_of_the_state() {
    let to = |pool| {
        let to = Transfer {
            owner: 9,
            sender: None,
            receiver: key(9).address(0).unwrap().receiver,
            value_zat: 1_000,
            memo: memo("test"),
        };
        transaction(pool, &[to])
    };
    let (paid, older) = (to(Pool::Paid), to(Pool::Older));
    let before = blocks(HEIGHT - 1, &[&[&paid, &older, &older, &older]]);
    let mut state = before.state_at(HEIGHT - 1);
    // Two leaves and a parent with two below it.
    let leaf = format!("01{}", "00".repeat(32));
    state.sapling_tree = format!("{leaf}{leaf}01{leaf}");
    let start = before.0[0].chain_metadata.unwrap();
    let sapling = 4;
    let (orchard, ironwood) = (
        start.orchard_commitment_tree_size,
        start.ironwood_commitment_tree_size,
    );
    assert!(ironwood > 0 && orchard > ironwood && orchard != sapling && ironwood != sapling);

    let (_tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    let birthday = AccountBirthday::from_parts(state.to_chain_state().unwrap(), None);
    wallet.import(0, &key(1), &birthday).unwrap();
    let prior = wallet.prior(&state).unwrap();
    let mut raw = chain().0;
    raw[0].prev_hash = before.0[0].hash.clone();
    let on = |from: [u32; 3]| {
        let mut raw = raw.clone();
        for block in &mut raw {
            let stated = sizes(block);
            stated.sapling_commitment_tree_size += from[0];
            stated.orchard_commitment_tree_size += from[1];
            stated.ironwood_commitment_tree_size += from[2];
        }
        check(HEIGHT..=HEIGHT + 2, &prior, raw)
    };
    assert!(on([sapling, orchard, ironwood]).is_ok());
    for wrong in [
        [0, orchard, ironwood],
        [sapling, 0, ironwood],
        [sapling, orchard, 0],
        [orchard, sapling, ironwood],
    ] {
        let refusal = on(wrong).unwrap_err();
        assert_eq!(
            (refusal.height, refusal.flaw),
            (HEIGHT, Flaw::TreeSize),
            "{wrong:?}"
        );
    }
}
