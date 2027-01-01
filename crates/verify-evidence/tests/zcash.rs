//! The Zcash half: what is asked of a transaction, in which order, and what is said about it.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod world;

use verify_evidence::{counted, payment, Failure, Paid, Payment};
use world::support::{incoming, memo, transaction, Pool, TestTransaction, Transfer, HEIGHT};
use world::{at, pays, shop, to, Server, NONCE};
use zcash_watch::{Output, Place, SourceError};

/// The Zcash half of `made`, with the key of the first account.
async fn ask(server: &Server, made: &TestTransaction) -> Result<Payment, Failure> {
    payment(server, &incoming(1), &shop(), &made.txid).await
}

async fn mined(made: &TestTransaction) -> Result<Payment, Failure> {
    ask(&at(made, Place::Mined(HEIGHT)), made).await
}

fn paid(nonce: &str, value_zat: u64) -> Paid {
    Paid {
        nonce: nonce.to_owned(),
        value_zat,
    }
}

#[tokio::test]
async fn a_payment_to_the_shop_is_found() {
    let made = transaction(Pool::Paid, &[to(1, 5, 1_000_000, &pays(NONCE))]);
    let found = mined(&made).await.unwrap();
    assert_eq!(found.block(), (HEIGHT, 3));
    assert_eq!(found.shop(), shop().text);
    assert_eq!(found.paid(), [paid(NONCE, 1_000_000)]);
}

/// One transaction can pay two invoices, and one invoice in two outputs.
#[tokio::test]
async fn each_invoice_of_a_transaction_has_its_sum() {
    let made = transaction(
        Pool::Paid,
        &[
            to(1, 5, 1, "no invoice"),
            to(1, 5, 10, &pays("one")),
            to(1, 5, 200, &pays("two")),
            to(1, 5, 30, &pays("one")),
        ],
    );
    let mut found = mined(&made).await.unwrap().paid().to_vec();
    // The builder puts the outputs in an order of its own.
    found.sort_unstable_by_key(|paid| paid.value_zat);
    assert_eq!(found, [paid("one", 40), paid("two", 200)]);
}

#[tokio::test]
async fn a_transaction_that_pays_the_shop_nothing_is_a_mismatch() {
    let made = |transfers: &[Transfer]| transaction(Pool::Paid, transfers);
    for (what, made) in [
        (
            "another address of the key",
            made(&[to(1, 6, 100, &pays(NONCE))]),
        ),
        ("another account", made(&[to(2, 5, 100, &pays(NONCE))])),
        ("no value", made(&[to(1, 5, 0, &pays(NONCE))])),
        (
            "the older pool",
            transaction(Pool::Older, &[to(1, 5, 100, &pays(NONCE))]),
        ),
    ] {
        let end = mined(&made).await.unwrap_err();
        assert_eq!(end, Failure::NoPaymentToTheShop, "{what}");
        assert_eq!(end.to_string(), "MISMATCH no-payment-to-the-shop");
    }
}

/// The address, the value and the memo have to be those of one output.
#[tokio::test]
async fn an_invoice_named_on_another_output_does_not_count() {
    for other in [
        to(1, 6, 100, &pays(NONCE)),
        to(1, 5, 0, &pays(NONCE)),
        to(2, 5, 100, &pays(NONCE)),
    ] {
        let made = transaction(Pool::Paid, &[to(1, 5, 100, "x402:v1:nonce="), other]);
        let end = mined(&made).await.unwrap_err();
        assert_eq!(end, Failure::NoInvoiceInTheMemo);
        assert_eq!(end.to_string(), "MISMATCH no-invoice-in-the-memo");
    }
}

/// The outputs to the shop stay closed to every other key.
#[tokio::test]
async fn the_key_of_another_account_opens_nothing() {
    let made = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let server = at(&made, Place::Mined(HEIGHT));
    let end = payment(&server, &incoming(2), &shop(), &made.txid).await;
    assert_eq!(end, Err(Failure::NoPaymentToTheShop));
}

#[tokio::test]
async fn a_transaction_counts_from_the_depth_the_service_waits_for() {
    let made = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let end = |place, tip| {
        let made = &made;
        async move {
            let server = Server {
                tip: Ok(tip),
                ..at(made, place)
            };
            ask(&server, made).await.map(|found| found.block().1)
        }
    };
    let mined = Place::Mined(HEIGHT);
    assert_eq!(end(mined, HEIGHT + 2).await, Ok(3));
    assert_eq!(end(mined, HEIGHT + 1000).await, Ok(1001));
    for (place, tip) in [
        (mined, HEIGHT + 1),
        (mined, HEIGHT),
        // The server went back between its two answers.
        (mined, HEIGHT - 1),
        (Place::Mempool, HEIGHT + 1000),
        (Place::NotOnChain, HEIGHT + 1000),
    ] {
        let end = end(place, tip).await.unwrap_err();
        assert_eq!(end, Failure::ZcashNotConfirmed, "{place:?} {tip}");
        assert_eq!(
            end.to_string(),
            "NOT CHECKED zcash-transaction-not-confirmed"
        );
    }
}

/// What a server does not say speaks for nothing and against nothing.
#[tokio::test]
async fn a_server_without_a_usable_answer_is_no_mismatch() {
    let made = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let good = || at(&made, Place::Mined(HEIGHT));
    for error in [
        SourceError::Deadline,
        SourceError::Unavailable,
        SourceError::TooMuch,
        SourceError::Answer("tip height"),
    ] {
        let first = Server {
            transaction: Err(error.clone()),
            ..good()
        };
        let second = Server {
            tip: Err(error.clone()),
            ..good()
        };
        for server in [first, second] {
            let end = ask(&server, &made).await.unwrap_err();
            assert_eq!(end, Failure::ZcashServer(error.clone()));
            assert_eq!(
                end.to_string(),
                format!("{error}\nNOT CHECKED zcash-server")
            );
        }
    }
    let empty = Server {
        transaction: Ok(None),
        ..good()
    };
    let end = ask(&empty, &made).await.unwrap_err();
    assert_eq!(end, Failure::ZcashNotFound);
    assert_eq!(end.to_string(), "NOT CHECKED zcash-transaction-not-found");
}

/// The id is computed here: a server that sends another payment to the same shop is not believed.
#[tokio::test]
async fn bytes_of_another_transaction_are_not_read() {
    let asked = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let sent = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let end = ask(&at(&sent, Place::Mined(HEIGHT)), &asked).await;
    assert_eq!(
        end.unwrap_err().to_string(),
        "the bytes are a transaction with another id than the one asked for\n\
         NOT CHECKED zcash-transaction-unreadable"
    );
}

fn output(index: u32, value_zat: u64, text: &str) -> Output {
    Output {
        index,
        receiver: shop().receiver,
        value_zat,
        memo: Box::new(memo(text)),
    }
}

/// In the order of the transaction, and never with a sum that went round.
#[test]
fn values_add_up_by_nonce_or_not_at_all() {
    let two = [
        // One without a nonce does not hide those after it.
        output(0, 9, "no invoice"),
        output(1, 5, &pays("b")),
        output(2, 7, &pays("a")),
        output(3, u64::MAX - 5, &pays("b")),
    ];
    let shop = shop().receiver;
    assert_eq!(
        counted(&two, &shop),
        Ok(vec![paid("b", u64::MAX), paid("a", 7)])
    );
    let over = [&two[..], &[output(4, 1, &pays("b"))]].concat();
    let error = counted(&over, &shop).unwrap_err().to_string();
    assert!(
        error.ends_with("\nNOT CHECKED zcash-transaction-unreadable"),
        "{error}"
    );
}
