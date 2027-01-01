//! What a transaction pays is read from the bytes a server returned, with the key of one account.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use support::{
    birthday, blocks, change_receiver, data_dir, incoming, key, memo, scan, transaction, Pool,
    TestTransaction, Transfer, HEIGHT,
};
use zcash_watch::{
    read_incoming, read_payment, AccountKeys, ChainSource, Found, PaymentError, Place, SourceError,
    Wallet, WalletScan,
};

const TIP: u32 = HEIGHT + 10;

/// A server that holds the transactions it was given and counts what it is asked.
#[derive(Default)]
struct Server {
    held: HashMap<[u8; 32], Found>,
    asked: AtomicUsize,
}

impl Server {
    fn holding(transactions: &[(&TestTransaction, Place)]) -> Self {
        let held = transactions
            .iter()
            .map(|(transaction, place)| {
                let found = Found {
                    bytes: transaction.bytes.clone(),
                    place: *place,
                };
                (transaction.txid, found)
            })
            .collect();
        Self {
            held,
            asked: AtomicUsize::new(0),
        }
    }
}

impl ChainSource for Server {
    async fn tip(&self) -> Result<u32, SourceError> {
        Ok(TIP)
    }

    async fn transaction(&self, txid: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        self.asked.fetch_add(1, Ordering::SeqCst);
        Ok(self.held.get(txid).cloned())
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        Ok(Vec::new())
    }
}

fn to(seed: u8, position: u32, value_zat: u64, text: &str) -> Transfer {
    Transfer {
        owner: seed,
        sender: None,
        receiver: key(seed).address(position).unwrap().receiver,
        value_zat,
        memo: memo(text),
    }
}

fn mined(transaction: &TestTransaction) -> Found {
    Found {
        bytes: transaction.bytes.clone(),
        place: Place::Mined(HEIGHT),
    }
}

/// From the wallet's word to the payment: the wallet names a transaction, the server is asked for
/// it once, and the memo read from its bytes is the memo that was paid.
#[tokio::test]
async fn the_memo_read_is_the_memo_paid_with_one_fetch_for_each_transaction() {
    let (tmp, dir) = data_dir();
    let mut wallet = Wallet::open(&dir).unwrap();
    wallet.import(0, &key(1), &birthday(HEIGHT)).unwrap();
    let first = transaction(Pool::Paid, &[to(1, 5, 12_345, "x402:v1:nonce=first")]);
    let second = transaction(Pool::Paid, &[to(1, 6, 777, "x402:v1:nonce=second")]);
    scan(&mut wallet, &blocks(HEIGHT, &[&[&first, &second]]));
    let server = Server::holding(&[
        (&first, Place::Mined(HEIGHT)),
        (&second, Place::Mined(HEIGHT)),
    ]);

    let account = wallet.viewing_key(0).unwrap().unwrap();
    let mut read = Vec::new();
    for detected in wallet.detected_since(HEIGHT - 1).unwrap() {
        let found = server.transaction(&detected.txid).await.unwrap().unwrap();
        let tip = server.tip().await.unwrap();
        read.push(read_payment(&account, &detected.txid, &found, tip).unwrap());
    }
    assert_eq!(server.asked.load(Ordering::SeqCst), 2);
    assert_eq!(read.len(), 2);
    for (paid, position, value_zat, text) in [
        (&first, 5, 12_345, "x402:v1:nonce=first"),
        (&second, 6, 777, "x402:v1:nonce=second"),
    ] {
        let payment = read.iter().find(|p| p.txid == paid.txid).unwrap();
        assert_eq!(payment.place, Place::Mined(HEIGHT));
        assert_eq!(payment.elsewhere, 0);
        let [output] = &payment.outputs[..] else {
            unreachable!("{payment:?}")
        };
        assert_eq!(output.value_zat, value_zat);
        assert_eq!(output.memo[..], memo(text)[..]);
        assert_eq!(output.receiver, key(1).address(position).unwrap().receiver);
    }

    // The memo went through the wallet's hands and not into its file.
    drop(wallet);
    for entry in std::fs::read_dir(tmp.path()).unwrap() {
        let bytes = std::fs::read(entry.unwrap().path()).unwrap();
        let memo = b"x402:v1:nonce=";
        assert!(!bytes.windows(memo.len()).any(|part| part == memo));
    }
}

/// Two merchants of one account are told apart by the receiver of the output: one at a position
/// where the older shielded pool has an address too, one at a position where it has none. A
/// position that was given to nobody matches neither.
#[test]
fn two_positions_of_one_account_are_told_apart_by_the_receiver() {
    let account = key(1);
    let (first, second) = support::positions_with_and_without_an_older_address(1);
    let unissued = first.max(second) + 1;
    let merchants = [
        account.address(first).unwrap().receiver,
        account.address(second).unwrap().receiver,
    ];
    let paid = transaction(
        Pool::Paid,
        &[
            to(1, first, 100, "a"),
            to(1, second, 200, "b"),
            to(1, unissued, 300, "c"),
        ],
    );
    let payment = read_payment(&account, &paid.txid, &mined(&paid), TIP).unwrap();
    assert_eq!(payment.outputs.len(), 3);
    let value_to = |receiver: &[u8; 43]| -> Vec<u64> {
        payment
            .outputs
            .iter()
            .filter(|output| &output.receiver == receiver)
            .map(|output| output.value_zat)
            .collect()
    };
    assert_eq!(value_to(&merchants[0]), [100]);
    assert_eq!(value_to(&merchants[1]), [200]);
    let stray: Vec<_> = payment
        .outputs
        .iter()
        .filter(|output| !merchants.contains(&output.receiver))
        .collect();
    assert_eq!(stray.len(), 1);
    assert_eq!(stray[0].value_zat, 300);
    // Each output at its own place in the transaction, in rising order.
    let indexes: Vec<u32> = payment.outputs.iter().map(|o| o.index).collect();
    assert!(
        indexes.windows(2).all(|pair| pair[0] < pair[1]),
        "{indexes:?}"
    );
}

/// The key of an account reads the payments of that account and of no other, in both directions.
#[test]
fn a_payment_is_read_with_the_key_of_its_own_account_only() {
    let to_first = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let to_second = transaction(Pool::Paid, &[to(2, 0, 200, "b")]);
    for (account, own, other) in [(1, &to_first, &to_second), (2, &to_second, &to_first)] {
        let own = read_payment(&key(account), &own.txid, &mined(own), TIP).unwrap();
        assert_eq!(own.outputs.len(), 1);
        let other = read_payment(&key(account), &other.txid, &mined(other), TIP).unwrap();
        assert_eq!(other.outputs, []);
        assert_eq!(other.elsewhere, 0);
    }
}

/// An output that the account sent to someone else is read by its key and is no payment to it.
#[test]
fn an_output_the_account_sent_is_not_a_payment_to_it() {
    let sent = transaction(
        Pool::Paid,
        &[Transfer {
            sender: Some(1),
            ..to(2, 0, 100, "a")
        }],
    );
    let payment = read_payment(&key(1), &sent.txid, &mined(&sent), TIP).unwrap();
    assert_eq!(payment.outputs, []);
    assert_eq!(payment.elsewhere, 0);
    let received = read_payment(&key(2), &sent.txid, &mined(&sent), TIP).unwrap();
    assert_eq!(received.outputs.len(), 1);
}

/// A server that answers a question about one transaction with another one is not believed,
/// though the other pays the same account.
#[test]
fn bytes_of_another_transaction_are_refused_before_they_are_read() {
    let asked = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let returned = transaction(Pool::Paid, &[to(1, 0, 100_000, "a")]);
    assert_eq!(
        read_payment(&key(1), &asked.txid, &mined(&returned), TIP),
        Err(PaymentError::OtherTransaction)
    );
    let mut reversed = asked.txid;
    reversed.reverse();
    assert_eq!(
        read_payment(&key(1), &reversed, &mined(&asked), TIP),
        Err(PaymentError::OtherTransaction)
    );
}

#[test]
fn bytes_that_are_not_one_transaction_are_refused() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let with = |bytes: Vec<u8>| Found {
        bytes,
        place: Place::Mined(HEIGHT),
    };
    let mut longer = paid.bytes.clone();
    longer.push(0);
    let mut twice = paid.bytes.clone();
    twice.extend_from_slice(&paid.bytes);
    let shorter = paid.bytes[..paid.bytes.len() - 1].to_vec();
    for bytes in [longer, twice, shorter, Vec::new(), vec![0; 64]] {
        let size = bytes.len();
        assert_eq!(
            read_payment(&key(1), &paid.txid, &with(bytes), TIP),
            Err(PaymentError::NotATransaction),
            "{size} bytes"
        );
    }
}

/// An output to the same receiver in the older pool is told to the caller and is no payment.
#[test]
fn an_output_in_another_pool_is_reported_and_not_counted() {
    let older = transaction(Pool::Older, &[to(1, 0, 100, "a"), to(1, 0, 50, "b")]);
    let payment = read_payment(&key(1), &older.txid, &mined(&older), TIP).unwrap();
    assert_eq!(payment.outputs, []);
    assert_eq!(payment.elsewhere, 2);
}

/// Where the server placed the transaction is handed on; it changes nothing of what is read.
#[test]
fn a_transaction_is_read_wherever_the_server_placed_it() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    for place in [Place::Mined(HEIGHT), Place::Mempool, Place::NotOnChain] {
        let found = Found {
            bytes: paid.bytes.clone(),
            place,
        };
        let payment = read_payment(&key(1), &paid.txid, &found, TIP).unwrap();
        assert_eq!(payment.place, place);
        assert_eq!(payment.outputs.len(), 1);
        assert_eq!(payment.outputs[0].value_zat, 100);
    }
}

#[test]
fn an_output_is_shown_without_its_memo_and_receiver() {
    let paid = transaction(Pool::Paid, &[to(1, 0, 100, "x402:v1:nonce=shown")]);
    let payment = read_payment(&key(1), &paid.txid, &mined(&paid), TIP).unwrap();
    let shown = format!("{payment:?}");
    assert!(shown.contains("value_zat: 100"), "{shown}");
    assert!(
        !shown.contains("memo") && !shown.contains("receiver"),
        "{shown}"
    );
}

/// The two ways to open an output agree on every transaction: with the full key, which decides about
/// money, and with the incoming key alone.
#[test]
fn an_incoming_key_opens_the_payments_that_the_full_key_opens() {
    let sent = |transfer: Transfer| Transfer {
        sender: Some(1),
        ..transfer
    };
    let change = Transfer {
        receiver: change_receiver(1),
        ..to(1, 0, 70, "change")
    };
    // Each with the values that the first account is paid.
    let table: [(&str, Pool, Vec<Transfer>, &[u64]); 6] = [
        ("one payment", Pool::Paid, vec![to(1, 0, 100, "a")], &[100]),
        (
            "two addresses, another account and nothing",
            Pool::Paid,
            vec![
                to(1, 3, 1, "a"),
                to(2, 0, 2, "b"),
                to(1, 9, 3, "c"),
                to(1, 3, 0, "d"),
            ],
            &[0, 1, 3],
        ),
        ("another account", Pool::Paid, vec![to(2, 0, 100, "a")], &[]),
        (
            "sent by the account",
            Pool::Paid,
            vec![sent(to(2, 0, 100, "a"))],
            &[],
        ),
        (
            "its change",
            Pool::Paid,
            vec![change, to(1, 0, 5, "a")],
            &[5],
        ),
        ("the older pool", Pool::Older, vec![to(1, 0, 100, "a")], &[]),
    ];
    for (what, pool, transfers, paid) in table {
        let made = transaction(pool, &transfers);
        let full = read_payment(&key(1), &made.txid, &mined(&made), TIP).unwrap();
        let opened = read_incoming(&incoming(1), &made.txid, &mined(&made), TIP).unwrap();
        let mut values: Vec<u64> = opened.iter().map(|output| output.value_zat).collect();
        values.sort_unstable();
        assert_eq!(values, paid, "{what}");
        // Not `assert_eq!`: an output is shown without its memo and receiver.
        assert!(opened == full.outputs, "{what}: {opened:?} {full:?}");
    }
}

#[test]
fn an_incoming_key_reads_nothing_from_other_bytes() {
    let asked = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let returned = transaction(Pool::Paid, &[to(1, 0, 100, "a")]);
    let read = |found: &Found| read_incoming(&incoming(1), &asked.txid, found, TIP);
    assert_eq!(read(&mined(&asked)).unwrap().len(), 1);
    assert_eq!(read(&mined(&returned)), Err(PaymentError::OtherTransaction));
    let mut longer = mined(&asked);
    longer.bytes.push(0);
    assert_eq!(read(&longer), Err(PaymentError::NotATransaction));
}
