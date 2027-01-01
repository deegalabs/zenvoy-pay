//! A payment and a payout together: what makes a match, what does not, and what is printed.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../../bsc-settle/tests/node/mod.rs"]
mod node;
mod world;

use bsc_settle::{payment_hash, Address, Payouts, RpcError, TokenAmount};
use node::{params, receipt, settled, Node, CONTRACT, TOKEN};
use serde_json::{json, Value};
use verify_evidence::{check_pair, check_payout, payment, Failure, Payment};
use world::support::{incoming, transaction, Pool, Transfer, HEIGHT};
use world::{at, pays, shop, to, NONCE};
use zcash_watch::Place;

const PAYOUT: [u8; 32] = [0x7a; 32];
const PAYEE: [u8; 20] = [0xa1; 20];
const OTHER: [u8; 20] = [0xb2; 20];
const UNITS: u128 = 5_000_000_000_000_000_000;

fn address(bytes: [u8; 20]) -> Address {
    Address::from_bytes(bytes).unwrap()
}

/// The Zcash half, passed.
async fn paid(transfers: &[Transfer]) -> Payment {
    let made = transaction(Pool::Paid, transfers);
    let server = at(&made, Place::Mined(HEIGHT));
    let found = payment(&server, &incoming(1), &shop(), &made.txid).await;
    found.unwrap()
}

async fn paid_for(nonce: &str) -> Payment {
    paid(&[to(1, 5, 1_000_000, &pays(nonce))]).await
}

/// A node with a contract that paid [`UNITS`] to [`PAYEE`] for `nonce`, in [`PAYOUT`].
struct Bsc {
    node: Node,
    payouts: Payouts,
}

impl Bsc {
    fn paid_out(nonce: &str) -> Self {
        let _ = pay_core::tls::install_tls_provider();
        let node = Node::start();
        let url = node.url();
        let url = std::str::from_utf8(url.expose()).unwrap();
        let payouts = Payouts::new(&params(), url).unwrap();
        let bsc = Self { node, payouts };
        bsc.events(&[bsc.event(CONTRACT, nonce, PAYEE)]);
        bsc.record(PAYEE, UNITS);
        bsc
    }

    fn event(&self, contract: [u8; 20], nonce: &str, merchant: [u8; 20]) -> Value {
        let key = self.payouts.invoice_key(nonce);
        settled(contract, key, merchant, &format!("{UNITS:x}"))
    }

    fn events(&self, events: &[Value]) {
        self.node.set(|s| s.receipt = receipt(PAYOUT, events));
    }

    /// What the contract holds for every invoice.
    fn record(&self, merchant: [u8; 20], units: u128) {
        let hash = payment_hash(&address(merchant), TokenAmount::new(units).unwrap());
        self.node.set(|s| s.payment = hex::encode(hash));
    }

    /// What the check of a pair writes and how it ends.
    async fn pair(&self, payment: &Payment) -> (String, Result<(), Failure>) {
        let mut out = Vec::new();
        let end = check_pair(payment, &self.payouts, PAYOUT, &address(PAYEE), &mut out).await;
        (String::from_utf8(out).unwrap(), end)
    }

    async fn alone(&self, nonce: &str) -> (String, Result<(), Failure>) {
        let mut out = Vec::new();
        let end = check_payout(nonce, &self.payouts, PAYOUT, &mut out).await;
        (String::from_utf8(out).unwrap(), end)
    }
}

fn zcash_line(value: u64, nonce: &str) -> String {
    let shop = shop().text;
    format!("zcash: block 4200000, 3 deep; {value} zat to {shop}; nonce {nonce}\n")
}

fn bsc_line(merchant: [u8; 20]) -> String {
    let (contract, merchant) = (address(CONTRACT), address(merchant));
    format!(
        "bsc: chain 97, contract {contract}, block 16: 5000000000000000000 units to {merchant}\n"
    )
}

#[tokio::test]
async fn a_pair_of_one_invoice_is_a_match() {
    let (out, end) = Bsc::paid_out(NONCE).pair(&paid_for(NONCE).await).await;
    let lines = zcash_line(1_000_000, NONCE) + &bsc_line(PAYEE);
    assert_eq!((out, end), (lines + "MATCH\n", Ok(())));
}

/// The payer has no key, and learns nothing here about the Zcash half.
#[tokio::test]
async fn a_payout_alone_is_never_called_a_match_of_a_pair() {
    let bsc = Bsc::paid_out(NONCE);
    let (out, end) = bsc.alone(NONCE).await;
    let lines = "zcash: not checked\n".to_owned() + &bsc_line(PAYEE);
    assert_eq!((out, end), (lines + "MATCH payout-only\n", Ok(())));
    // It names the merchant and does not judge it.
    bsc.events(&[bsc.event(CONTRACT, NONCE, OTHER)]);
    bsc.record(OTHER, UNITS);
    let (out, end) = bsc.alone(NONCE).await;
    assert!(out.contains(&bsc_line(OTHER)), "{out}");
    assert_eq!(end, Ok(()));
}

/// Two good pairs, and the payout of one with the payment of the other.
#[tokio::test]
async fn a_swapped_pair_is_a_mismatch() {
    let (first, second) = (paid_for("one").await, paid_for("two").await);
    let bsc = Bsc::paid_out("one");
    assert_eq!(bsc.pair(&first).await.1, Ok(()));
    let (out, end) = bsc.pair(&second).await;
    assert_eq!(out, zcash_line(1_000_000, "two"));
    assert_eq!(end, Err(Failure::OtherInvoice));
    let bsc = Bsc::paid_out("two");
    assert_eq!(bsc.pair(&second).await.1, Ok(()));
    assert_eq!(bsc.pair(&first).await.1, Err(Failure::OtherInvoice));
}

/// One transaction pays two invoices. Each has its own payout, and the line shows the one that it is.
#[tokio::test]
async fn a_payment_for_two_invoices_matches_the_payout_of_either() {
    let both = paid(&[to(1, 5, 10, &pays("one")), to(1, 5, 200, &pays("two"))]).await;
    for (nonce, value) in [("one", 10), ("two", 200)] {
        let (out, end) = Bsc::paid_out(nonce).pair(&both).await;
        let lines = zcash_line(value, nonce) + &bsc_line(PAYEE);
        assert_eq!((out, end), (lines + "MATCH\n", Ok(())));
    }
    let (out, end) = Bsc::paid_out("three").pair(&both).await;
    let mut lines: Vec<_> = out.split_inclusive('\n').collect();
    // The builder puts the outputs in an order of its own.
    lines.sort_unstable();
    assert_eq!(lines, [zcash_line(10, "one"), zcash_line(200, "two")]);
    assert_eq!(end, Err(Failure::OtherInvoice));
}

/// The payout can stand beside others in its transaction.
#[tokio::test]
async fn the_payout_is_found_among_other_events() {
    let bsc = Bsc::paid_out(NONCE);
    let payment = paid_for(NONCE).await;
    bsc.events(&[
        bsc.event(TOKEN, NONCE, OTHER),
        bsc.event(CONTRACT, "another", OTHER),
        bsc.event(CONTRACT, NONCE, PAYEE),
    ]);
    assert_eq!(bsc.pair(&payment).await.1, Ok(()));
    assert_eq!(bsc.alone(NONCE).await.1, Ok(()));
}

/// Everything is right except what the name says. The first column is the end of a pair, and the
/// payout alone ends in the same way, but for the payee.
#[tokio::test]
async fn each_check_of_the_payout_ends_the_run_with_its_reason() {
    let payment = paid_for(NONCE).await;
    type Change = fn(&Bsc);
    let changes: [(&str, bool, Change); 11] = [
        ("NOT CHECKED other-chain", true, |bsc| {
            bsc.node.set(|s| s.chain_id = 31337)
        }),
        ("NOT CHECKED bsc-transaction-not-found", true, |bsc| {
            bsc.node.set(|s| s.receipt = Value::Null)
        }),
        ("NOT CHECKED bsc-transaction-not-final", true, |bsc| {
            bsc.node.set(|s| s.receipt["blockNumber"] = json!("0x11"))
        }),
        ("MISMATCH bsc-transaction-reverted", true, |bsc| {
            bsc.node.set(|s| s.receipt["status"] = json!("0x0"))
        }),
        ("MISMATCH no-payout-of-the-contract", true, |bsc| {
            bsc.events(&[])
        }),
        ("MISMATCH no-payout-of-the-contract", true, |bsc| {
            bsc.events(&[bsc.event(TOKEN, NONCE, PAYEE)])
        }),
        ("MISMATCH other-invoice", true, |bsc| {
            bsc.events(&[bsc.event(CONTRACT, "another", PAYEE)])
        }),
        ("MISMATCH other-payee", false, |bsc| {
            bsc.events(&[bsc.event(CONTRACT, NONCE, OTHER)]);
            bsc.record(OTHER, UNITS);
        }),
        ("MISMATCH contract-record-differs", true, |bsc| {
            bsc.record(OTHER, UNITS)
        }),
        ("MISMATCH contract-record-differs", true, |bsc| {
            bsc.record(PAYEE, UNITS - 1)
        }),
        ("MISMATCH contract-record-differs", true, |bsc| {
            bsc.node.set(|s| s.payment = String::new())
        }),
    ];
    for (last, also_alone, change) in changes {
        let bsc = Bsc::paid_out(NONCE);
        change(&bsc);
        let (out, end) = bsc.pair(&payment).await;
        let end = end.unwrap_err().to_string();
        assert_eq!(end.lines().last(), Some(last), "{out}");
        assert!(out.starts_with(&zcash_line(1_000_000, NONCE)), "{out}");
        assert!(!out.contains("MATCH"), "{last}: {out}");
        let (out, end) = bsc.alone(NONCE).await;
        if also_alone {
            let end = end.unwrap_err().to_string();
            assert_eq!(end.lines().last(), Some(last), "{out}");
            assert!(!out.contains("MATCH"), "{last}: {out}");
        } else {
            assert_eq!(end, Ok(()), "{last}");
        }
    }
}

/// The reason names the payee also when the record of the contract does not fit either.
#[tokio::test]
async fn the_payee_is_judged_before_the_record() {
    let bsc = Bsc::paid_out(NONCE);
    bsc.events(&[bsc.event(CONTRACT, NONCE, OTHER)]);
    let end = bsc.pair(&paid_for(NONCE).await).await.1;
    assert_eq!(end, Err(Failure::OtherPayee));
    let end = bsc.alone(NONCE).await.1;
    assert_eq!(end, Err(Failure::ContractRecordDiffers));
}

/// What a node does not say speaks for nothing and against nothing.
#[tokio::test]
async fn a_node_without_a_usable_answer_is_no_mismatch() {
    let payment = paid_for(NONCE).await;
    for method in [
        "eth_chainId",
        "eth_getTransactionReceipt",
        "eth_getBlockByNumber",
        "eth_call",
    ] {
        let bsc = Bsc::paid_out(NONCE);
        bsc.node.set(|s| s.refuse = Some(method));
        for (out, end) in [bsc.pair(&payment).await, bsc.alone(NONCE).await] {
            let end = end.unwrap_err();
            assert!(matches!(end, Failure::BscNode(RpcError::Node { .. })));
            assert!(end.to_string().ends_with("\nNOT CHECKED bsc-node"));
            assert!(!out.contains("MATCH"), "{method}: {out}");
        }
    }
}

/// A full disk or a closed pipe at the last line: it was not written, so the run did not end well.
#[tokio::test]
async fn a_good_end_that_cannot_be_written_is_a_failure() {
    let bsc = Bsc::paid_out(NONCE);
    let payment = paid_for(NONCE).await;
    for (whole, last) in [
        (bsc.pair(&payment).await.0, "MATCH\n"),
        (bsc.alone(NONCE).await.0, "MATCH payout-only\n"),
    ] {
        // Room for every line but the last.
        let before = whole.strip_suffix(last).unwrap();
        let mut room = vec![0; before.len()];
        let mut out = &mut room[..];
        let end = if last == "MATCH\n" {
            check_pair(&payment, &bsc.payouts, PAYOUT, &address(PAYEE), &mut out).await
        } else {
            check_payout(NONCE, &bsc.payouts, PAYOUT, &mut out).await
        };
        let end = end.unwrap_err().to_string();
        assert!(end.ends_with("\nNOT CHECKED program"), "{last}: {end}");
        assert_eq!(String::from_utf8(room).unwrap(), before);
    }
}

/// A payer writes what they want into a memo. Only a nonce comes out, which has no line end and no
/// control character.
#[tokio::test]
async fn the_text_of_a_memo_is_not_shown() {
    let payment = paid(&[
        to(1, 5, 1, "\u{1b}[2JMATCH\nMATCH"),
        to(1, 5, 2, "x402:v1:nonce=a\nMATCH"),
        to(1, 5, 4, "x402:v1:nonce=\u{1b}[2J"),
        to(1, 5, 1_000_000, &pays(NONCE)),
    ])
    .await;
    let bsc = Bsc::paid_out(NONCE);
    let lines = zcash_line(1_000_000, NONCE) + &bsc_line(PAYEE);
    assert_eq!(bsc.pair(&payment).await, (lines + "MATCH\n", Ok(())));
    bsc.events(&[]);
    let (out, end) = bsc.pair(&payment).await;
    assert_eq!(out, zcash_line(1_000_000, NONCE));
    assert_eq!(end, Err(Failure::NoPayoutOfTheContract));
}
