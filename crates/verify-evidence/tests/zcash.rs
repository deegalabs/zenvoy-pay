//! The Zcash half: what is asked of a transaction, in which order, and what is said about it.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

#[path = "../../zcash-watch/tests/support/mod.rs"]
mod support;

use support::{incoming, key, memo, transaction, Pool, TestTransaction, Transfer, HEIGHT};
use verify_evidence::{check, counted, Failure, Paid};
use zcash_watch::{Address, ChainSource, Found, Output, Place, SourceError};

/// The block of the transaction is 3 deep, which is what the service waits for.
const TIP: u32 = HEIGHT + 2;
const NONCE: &str = "-Abc_123";

/// A server that gives the same two answers to everybody.
struct Server {
    transaction: Result<Option<Found>, SourceError>,
    tip: Result<u32, SourceError>,
}

impl ChainSource for Server {
    async fn tip(&self) -> Result<u32, SourceError> {
        self.tip.clone()
    }

    async fn transaction(&self, _: &[u8; 32]) -> Result<Option<Found>, SourceError> {
        self.transaction.clone()
    }

    async fn mempool(&self) -> Result<Vec<[u8; 32]>, SourceError> {
        Err(SourceError::Unavailable)
    }
}

fn shop() -> Address {
    key(1).address(5).unwrap()
}

fn to(owner: u8, position: u32, value_zat: u64, text: &str) -> Transfer {
    Transfer {
        owner,
        sender: None,
        receiver: key(owner).address(position).unwrap().receiver,
        value_zat,
        memo: memo(text),
    }
}

fn pays(nonce: &str) -> String {
    format!("x402:v1:nonce={nonce}")
}

fn at(made: &TestTransaction, place: Place) -> Server {
    let bytes = made.bytes.clone();
    Server {
        transaction: Ok(Some(Found { bytes, place })),
        tip: Ok(TIP),
    }
}

/// What the check of `made` writes and how it ends, with the key of the first account.
async fn ask(server: &Server, made: &TestTransaction) -> (String, Failure) {
    let mut out = Vec::new();
    let end = check(server, &incoming(1), &shop(), &made.txid, &mut out).await;
    (String::from_utf8(out).unwrap(), end.unwrap_err())
}

async fn mined(made: &TestTransaction) -> (String, Failure) {
    ask(&at(made, Place::Mined(HEIGHT)), made).await
}

/// The good end says what was found, and that this is not the whole evidence.
#[tokio::test]
async fn a_payment_to_the_shop_is_shown_and_is_not_called_a_match() {
    let made = transaction(Pool::Paid, &[to(1, 5, 1_000_000, &pays(NONCE))]);
    let (out, end) = mined(&made).await;
    let shop = shop().text;
    assert_eq!(
        out,
        format!("zcash: block 4200000, 3 deep; 1000000 zat to {shop}; nonce -Abc_123\n")
    );
    assert_eq!(end, Failure::BscSide);
    assert_eq!(end.to_string(), "NOT CHECKED bsc-side");
}

/// One transaction can pay two invoices, and one invoice in two outputs.
#[tokio::test]
async fn each_invoice_of_a_transaction_has_its_line_and_its_sum() {
    let made = transaction(
        Pool::Paid,
        &[
            to(1, 5, 1, "no invoice"),
            to(1, 5, 10, &pays("one")),
            to(1, 5, 200, &pays("two")),
            to(1, 5, 30, &pays("one")),
        ],
    );
    let (out, end) = mined(&made).await;
    let mut lines: Vec<&str> = out.lines().collect();
    // The builder puts the outputs in an order of its own.
    lines.sort_unstable();
    let line = |rest: &str| {
        let (value, nonce) = rest.split_once(' ').unwrap();
        let shop = shop().text;
        format!("zcash: block {HEIGHT}, 3 deep; {value} zat to {shop}; nonce {nonce}")
    };
    assert_eq!(lines, [line("200 two"), line("40 one")]);
    assert_eq!(end, Failure::BscSide);
}

#[tokio::test]
async fn a_transaction_that_pays_the_shop_nothing_is_a_mismatch() {
    let paid = |transfers: &[Transfer]| transaction(Pool::Paid, transfers);
    for (what, made) in [
        (
            "another address of the key",
            paid(&[to(1, 6, 100, &pays(NONCE))]),
        ),
        ("another account", paid(&[to(2, 5, 100, &pays(NONCE))])),
        ("no value", paid(&[to(1, 5, 0, &pays(NONCE))])),
        (
            "the older pool",
            transaction(Pool::Older, &[to(1, 5, 100, &pays(NONCE))]),
        ),
    ] {
        let (out, end) = mined(&made).await;
        assert_eq!(
            (out.as_str(), &end),
            ("", &Failure::NoPaymentToTheShop),
            "{what}"
        );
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
        let (out, end) = mined(&made).await;
        assert_eq!((out.as_str(), &end), ("", &Failure::NoInvoiceInTheMemo));
        assert_eq!(end.to_string(), "MISMATCH no-invoice-in-the-memo");
    }
}

/// The outputs to the shop stay closed to every other key.
#[tokio::test]
async fn the_key_of_another_account_opens_nothing() {
    let made = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let server = at(&made, Place::Mined(HEIGHT));
    let mut out = Vec::new();
    let end = check(&server, &incoming(2), &shop(), &made.txid, &mut out).await;
    assert_eq!(end, Err(Failure::NoPaymentToTheShop));
    assert!(out.is_empty());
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
            let (out, end) = ask(&server, made).await;
            assert_eq!(out.is_empty(), end != Failure::BscSide);
            end
        }
    };
    let mined = Place::Mined(HEIGHT);
    assert_eq!(end(mined, HEIGHT + 2).await, Failure::BscSide);
    assert_eq!(end(mined, HEIGHT + 1000).await, Failure::BscSide);
    for (place, tip) in [
        (mined, HEIGHT + 1),
        (mined, HEIGHT),
        // The server went back between its two answers.
        (mined, HEIGHT - 1),
        (Place::Mempool, HEIGHT + 1000),
        (Place::NotOnChain, HEIGHT + 1000),
    ] {
        let end = end(place, tip).await;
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
            let (out, end) = ask(&server, &made).await;
            assert_eq!(
                (out.as_str(), &end),
                ("", &Failure::ZcashServer(error.clone()))
            );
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
    let (_, end) = ask(&empty, &made).await;
    assert_eq!(end, Failure::ZcashNotFound);
    assert_eq!(end.to_string(), "NOT CHECKED zcash-transaction-not-found");
}

/// The id is computed here: a server that sends another payment to the same shop is not believed.
#[tokio::test]
async fn bytes_of_another_transaction_are_not_read() {
    let asked = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let sent = transaction(Pool::Paid, &[to(1, 5, 100, &pays(NONCE))]);
    let (out, end) = ask(&at(&sent, Place::Mined(HEIGHT)), &asked).await;
    assert_eq!(out, "");
    assert_eq!(
        end.to_string(),
        "the bytes are a transaction with another id than the one asked for\n\
         NOT CHECKED zcash-transaction-unreadable"
    );
}

/// Whatever a payer writes into a memo that names no nonce stays out of the output.
#[tokio::test]
async fn a_memo_without_a_nonce_is_not_shown() {
    let made = transaction(Pool::Paid, &[to(1, 5, 100, "\u{1b}[2JMATCH\nMATCH")]);
    let (out, end) = mined(&made).await;
    assert_eq!((out.as_str(), end), ("", Failure::NoInvoiceInTheMemo));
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
    let paid = |nonce: &str, value_zat| Paid {
        nonce: nonce.to_owned(),
        value_zat,
    };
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
