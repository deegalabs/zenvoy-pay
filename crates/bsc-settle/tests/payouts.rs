//! The reader of payouts against a node on this machine: what it asks, in which order, and what it
//! takes for a payout.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod node;

use bsc_settle::{transaction_id, Address, PaidIn, Payouts, ReadError, RpcError};
use node::{params, receipt, settled, Node, CONTRACT, TOKEN};
use pay_core::params::LOCAL_CHAIN_ID;
use serde_json::{json, Value};

const TX: [u8; 32] = [0x7a; 32];
const FINAL: &str = "0x4444444444444444444444444444444444444444444444444444444444444444";

fn vector(index: usize) -> Value {
    let file: Value =
        serde_json::from_str(include_str!("../../../spec/vectors/keys.json")).unwrap();
    file["vectors"][index].clone()
}

fn text<'a>(vector: &'a Value, name: &str) -> &'a str {
    vector[name].as_str().unwrap()
}

fn word(vector: &Value, name: &str) -> [u8; 32] {
    let digits = text(vector, name).strip_prefix("0x").unwrap();
    hex::decode(digits).unwrap().try_into().unwrap()
}

fn merchant(vector: &Value) -> Address {
    text(vector, "merchant").parse().unwrap()
}

/// The event of the payout that a vector describes.
fn event(contract: [u8; 20], vector: &Value) -> Value {
    let amount: u128 = text(vector, "amount").parse().unwrap();
    let merchant = *merchant(vector).as_bytes();
    let key = word(vector, "invoice_key");
    settled(contract, key, merchant, &format!("{amount:x}"))
}

/// A reader of the node, which has the transaction with these events.
fn start(events: &[Value]) -> (Node, Payouts) {
    let _ = pay_core::tls::install_tls_provider();
    let node = Node::start();
    node.set(|s| s.receipt = receipt(TX, events));
    let url = node.url();
    let url = std::str::from_utf8(url.expose()).unwrap();
    let payouts = Payouts::new(&params(), url).unwrap();
    (node, payouts)
}

async fn refused(payouts: &Payouts) -> ReadError {
    payouts.paid_in(TX).await.unwrap_err()
}

fn methods(node: &Node) -> Vec<String> {
    let requests = node.state().requests.into_iter();
    requests
        .map(|r| r["method"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test]
async fn a_payout_is_read_and_compared_with_the_record_of_the_contract() {
    let vector = vector(1);
    let (node, payouts) = start(&[event(CONTRACT, &vector)]);
    let paid = payouts.paid_in(TX).await.unwrap();
    assert_eq!((paid.height, paid.events.len()), (16, 1));
    let event = paid.events[0];
    assert!(event.invoice_key == word(&vector, "invoice_key"));
    assert_eq!(
        event.invoice_key,
        payouts.invoice_key(text(&vector, "nonce"))
    );
    assert_eq!(event.merchant, merchant(&vector));
    assert_eq!(event.amount.to_string(), text(&vector, "amount"));

    // The height was final before the receipt was read.
    let asked = [
        "eth_chainId",
        "eth_getBlockByNumber",
        "eth_getTransactionReceipt",
    ];
    assert_eq!(methods(&node), asked);

    let record = |hash: String| node.set(|s| s.payment = hash);
    record(hex::encode(word(&vector, "payment_hash")));
    assert_eq!(payouts.is_recorded(&paid, &event).await, Ok(true));
    let request = node.state().requests.pop().unwrap();
    let key = hex::encode(event.invoice_key);
    let call = json!({
        "to": payouts.contract().to_string(),
        "data": format!("0xf25a0a89{key}"),
    });
    assert_eq!(request["params"], json!([call, { "blockHash": FINAL }]));
    // At the final block that the height was compared with: no other one is asked for.
    assert_eq!(methods(&node), [&asked[..], &["eth_call"]].concat());

    // Paid to another merchant, or another amount, or not paid at all.
    for other in [
        hex::encode(word(&self::vector(0), "payment_hash")),
        hex::encode(word(&self::vector(2), "payment_hash")),
        String::new(),
    ] {
        record(other);
        assert_eq!(payouts.is_recorded(&paid, &event).await, Ok(false));
    }
    node.set(|s| s.no_code = true);
    let error = payouts.is_recorded(&paid, &event).await;
    assert_eq!(error, Err(RpcError::Malformed("eth_call").into()));
}

#[tokio::test]
async fn only_this_event_of_this_contract_is_a_payout() {
    let (first, second) = (vector(0), vector(1));
    let mut other_event = event(CONTRACT, &first);
    other_event["topics"][0] = json!(format!("0x{}", "ab".repeat(32)));
    let mut no_topics = event(CONTRACT, &first);
    no_topics["topics"] = json!([]);
    let (_node, payouts) = start(&[
        event(TOKEN, &first),
        other_event.clone(),
        no_topics.clone(),
        event(CONTRACT, &second),
        event(CONTRACT, &first),
    ]);
    let paid = payouts.paid_in(TX).await.unwrap();
    let keys: Vec<_> = paid.events.iter().map(|e| e.invoice_key).collect();
    assert_eq!(
        keys,
        [word(&second, "invoice_key"), word(&first, "invoice_key")]
    );

    let (_node, payouts) = start(&[event(TOKEN, &first), other_event, no_topics]);
    assert!(payouts.paid_in(TX).await.unwrap().events.is_empty());
}

/// An event of the contract that says less, or more, than this program can read is no payout and no
/// proof that there was none.
#[tokio::test]
async fn an_event_that_cannot_be_read_is_an_answer_that_cannot_be_used() {
    let good = event(CONTRACT, &vector(1));
    let with = |change: &dyn Fn(&mut Value)| {
        let mut event = good.clone();
        change(&mut event);
        event
    };
    let zero = format!("0x{}", "0".repeat(64));
    let amount = good["data"].as_str().unwrap();
    let twice = format!("{amount}{}", &amount[2..]);
    for (what, event) in [
        (
            "a topic is missing",
            with(&|e| drop(e["topics"].as_array_mut().unwrap().pop())),
        ),
        (
            "a topic too many",
            with(&|e| {
                e["topics"]
                    .as_array_mut()
                    .unwrap()
                    .push(good["data"].clone())
            }),
        ),
        ("no amount", with(&|e| e["data"] = json!("0x"))),
        ("two amounts", with(&|e| e["data"] = json!(twice))),
        ("nothing paid", with(&|e| e["data"] = json!(zero))),
        (
            "more than an amount holds",
            with(&|e| e["data"] = json!(format!("0x{:0>64}", format!("1{}1", "0".repeat(31))))),
        ),
        ("no address", with(&|e| e["topics"][2] = json!(zero))),
        (
            "more than an address",
            with(&|e| e["topics"][2] = json!(format!("0x{}", "11".repeat(32)))),
        ),
        ("a short topic", with(&|e| e["topics"][1] = json!("0x11"))),
        ("no hexadecimal text", with(&|e| e["data"] = json!(7))),
        ("no contract", with(&|e| e["address"] = Value::Null)),
        ("no topics", with(&|e| e["topics"] = Value::Null)),
    ] {
        let (_node, payouts) = start(&[event]);
        let unread = ReadError::Node(RpcError::Malformed("eth_getTransactionReceipt"));
        assert_eq!(refused(&payouts).await, unread, "{what}");
    }
    let (node, payouts) = start(&[]);
    node.set(|s| drop(s.receipt.as_object_mut().unwrap().remove("logs")));
    let unread = ReadError::Node(RpcError::Malformed("eth_getTransactionReceipt"));
    assert_eq!(refused(&payouts).await, unread);
}

/// Everything else about the transaction is right each time.
#[tokio::test]
async fn a_transaction_counts_when_it_is_final_and_was_not_reverted() {
    let vector = vector(1);
    let (node, payouts) = start(&[event(CONTRACT, &vector)]);
    node.set(|s| s.receipt["status"] = json!("0x0"));
    assert_eq!(refused(&payouts).await, ReadError::Reverted);
    // A block that can still go away says nothing, not even that it was reverted.
    node.set(|s| s.receipt["blockNumber"] = json!("0x11"));
    assert_eq!(refused(&payouts).await, ReadError::NotFinal);
    node.set(|s| s.receipt["status"] = json!("0x1"));
    assert_eq!(refused(&payouts).await, ReadError::NotFinal);
    node.set(|s| s.receipt["blockNumber"] = json!("0xf"));
    assert_eq!(payouts.paid_in(TX).await.unwrap().height, 15);

    node.set(|s| s.receipt = Value::Null);
    assert_eq!(refused(&payouts).await, ReadError::NotFound);
    node.set(|s| s.receipt = receipt([0x7b; 32], &[event(CONTRACT, &vector)]));
    let other = RpcError::Malformed("eth_getTransactionReceipt");
    assert_eq!(refused(&payouts).await, ReadError::Node(other));
}

/// The block of the receipt is replaced, and another one at its height becomes final, between two
/// questions. What was read before is not taken for a part of the final chain.
#[tokio::test]
async fn a_receipt_that_was_replaced_before_its_height_was_final_is_not_final() {
    let (node, payouts) = start(&[event(CONTRACT, &vector(1))]);
    node.set(|s| {
        s.receipt["blockNumber"] = json!("0x11");
        s.after_receipt = Some((0x11, Value::Null));
    });
    assert_eq!(refused(&payouts).await, ReadError::NotFinal);
    assert_eq!(refused(&payouts).await, ReadError::NotFound);
}

#[tokio::test]
async fn a_node_on_another_chain_is_asked_nothing_more() {
    let (node, payouts) = start(&[event(CONTRACT, &vector(1))]);
    node.set(|s| s.chain_id = LOCAL_CHAIN_ID);
    let (expected, node_is_on) = (97, LOCAL_CHAIN_ID);
    let other = ReadError::WrongChain {
        expected,
        node: node_is_on,
    };
    assert_eq!(refused(&payouts).await, other);
    assert_eq!(methods(&node), ["eth_chainId"]);
}

#[tokio::test]
async fn a_question_without_an_answer_is_an_error_of_the_node() {
    let (node, payouts) = start(&[event(CONTRACT, &vector(1))]);
    let paid = payouts.paid_in(TX).await.unwrap();
    for method in [
        "eth_chainId",
        "eth_getTransactionReceipt",
        "eth_getBlockByNumber",
    ] {
        node.set(|s| s.refuse = Some(method));
        let error = refused(&payouts).await;
        assert!(
            matches!(error, ReadError::Node(RpcError::Node { .. })),
            "{error}"
        );
    }
    node.set(|s| s.refuse = Some("eth_call"));
    let error = payouts.is_recorded(&paid, &paid.events[0]).await;
    assert!(matches!(error, Err(ReadError::Node(RpcError::Node { .. }))));
}

#[test]
fn a_transaction_id_has_one_form() {
    let digits = "7a".repeat(32);
    assert_eq!(transaction_id(&format!("0x{digits}")), Some(TX));
    assert_eq!(
        transaction_id(&format!("0x{}", digits.to_uppercase())),
        Some(TX)
    );
    for wrong in [
        digits.clone(),
        format!("0X{digits}"),
        format!("0x{digits}00"),
        format!("0x{}", &digits[2..]),
        format!("0x{digits} "),
        "0x".to_owned(),
        String::new(),
    ] {
        assert_eq!(transaction_id(&wrong), None, "{wrong}");
    }
}

/// Neither the reader nor what it read shows the invoice key or the URL.
#[tokio::test]
async fn what_is_printed_for_a_developer_has_no_key_and_no_url() {
    let (_node, payouts) = start(&[event(CONTRACT, &vector(1))]);
    let paid: PaidIn = payouts.paid_in(TX).await.unwrap();
    let shown = format!("{payouts:?} {paid:?}");
    assert!(!shown.contains("127.0.0.1"), "{shown}");
    assert_eq!(format!("{paid:?}"), "PaidIn { height: 16, .. }");
}
