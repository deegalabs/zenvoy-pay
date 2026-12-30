//! The adapter against a node on this machine: what it refuses, and what it asks before it signs.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod node;

use bsc_settle::{BscSettlement, ConnectError, RpcError, SettleError};
use node::{params, secret, Node, OWNER, SETTLER, SETTLER_KEY};
use pay_core::params::LOCAL_CHAIN_ID;
use pay_core::settlement::{
    Attempt, Earlier, NotSent, Payout, PayoutOf, PayoutState, Reason, Sent, Settlement,
};

const DEPLOYMENT: &str = "eip155:97:0x5e5E5e5e5E5e5E5E5e5E5E5e5e5E5E5E5e5E5E5e";

async fn connect(node: &Node) -> Result<BscSettlement, ConnectError> {
    let _ = pay_core::tls::install_tls_provider();
    BscSettlement::connect(&params(), &node.url(), &secret(SETTLER_KEY)).await
}

/// The payee is neither the settler nor the owner, so that one cannot stand in for the other.
fn payout(chain: &BscSettlement) -> PayoutOf<BscSettlement> {
    Payout {
        deployment: chain.deployment().to_owned(),
        nonce_hash: chain.nonce_hash("nonce-1"),
        payee: "0x00000000000000000000000000000000000A11cE"
            .parse()
            .unwrap(),
        amount: "1".parse().unwrap(),
    }
}

fn named(chain: &BscSettlement, nonce: &str) -> PayoutOf<BscSettlement> {
    let mut payout = payout(chain);
    payout.nonce_hash = chain.nonce_hash(nonce);
    payout
}

/// The two calls of a payout without a transaction: the first signs and sends nothing, and the
/// call that hands the attempt in sends. The answer of that call.
async fn pay(chain: &BscSettlement, payout: &PayoutOf<BscSettlement>) -> Sent<SettleError> {
    let signed = chain.settle(payout, None).await.unwrap();
    assert_eq!(signed.note, None);
    let sent = chain.settle(payout, Some(&signed.attempt)).await.unwrap();
    assert_eq!(sent.attempt, signed.attempt);
    sent
}

/// What `settle` answers when nothing was signed and the payout had no transaction before.
fn not_sent(reason: Reason<SettleError>) -> NotSent<SettleError> {
    NotSent {
        earlier: Earlier::None,
        reason,
    }
}

#[tokio::test]
async fn the_owners_key_is_refused_and_the_settlers_key_starts() {
    let node = Node::start();
    let started = connect(&node).await.unwrap();
    // Callers store this text: another form of it would strand their invoices.
    assert_eq!(started.deployment(), DEPLOYMENT);

    node.set(|s| s.owner = SETTLER.to_owned());
    let refused = connect(&node).await.unwrap_err();
    assert!(matches!(refused, ConnectError::SettlerIsOwner(_)));
    assert!(refused.to_string().contains("contract's owner"));

    // The owner's key pasted into the file of the settler: the owner is named, not a mismatch.
    node.set(|s| s.settler = OWNER.to_owned());
    let refused = connect(&node).await.unwrap_err();
    assert!(matches!(refused, ConnectError::SettlerIsOwner(_)));
}

/// `tests/keys.rs` checks the functions; this checks that the adapter hands their answers on.
#[tokio::test]
async fn the_adapter_gives_the_keys_of_the_shared_vectors() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let file: serde_json::Value =
        serde_json::from_str(include_str!("../../../spec/vectors/keys.json")).unwrap();
    let text = |hash: [u8; 32]| format!("0x{}", hex::encode(hash));
    let mut checked = 0;
    for vector in file["vectors"].as_array().unwrap() {
        if vector["chain_id"] == 97 {
            let hash = chain.nonce_hash(vector["nonce"].as_str().unwrap());
            assert_eq!(text(hash), vector["nonce_hash"]);
            assert_eq!(text(chain.invoice_key(&hash)), vector["invoice_key"]);
            checked += 1;
        }
    }
    assert_eq!(checked, 3);
}

#[tokio::test]
async fn a_key_that_is_not_the_contracts_settler_is_refused_with_both_addresses() {
    let node = Node::start();
    node.set(|s| s.settler = "11".repeat(20));
    let refused = connect(&node).await.unwrap_err();
    assert!(matches!(refused, ConnectError::NotTheSettler { .. }));
    let text = refused.to_string().to_lowercase();
    assert!(text.contains(SETTLER) && text.contains(&"11".repeat(20)));
}

#[tokio::test]
async fn a_contract_that_pays_in_another_token_is_refused_with_both_addresses() {
    let node = Node::start();
    node.set(|s| s.token = "11".repeat(20));
    let refused = connect(&node).await.unwrap_err();
    assert!(matches!(refused, ConnectError::WrongToken { .. }));
    let text = refused.to_string().to_lowercase();
    assert!(text.contains(&format!("token is 0x{}", hex::encode(node::TOKEN))));
    assert!(text.contains(&format!("pays in 0x{}", "11".repeat(20))));

    for at in [0, 10, 19] {
        let mut close = node::TOKEN;
        close[at] ^= 1;
        node.set(|s| s.token = hex::encode(close));
        let refused = connect(&node).await.unwrap_err();
        assert!(matches!(refused, ConnectError::WrongToken { .. }));
    }
    node.set(|s| s.token = String::new());
    let refused = connect(&node).await.unwrap_err();
    assert!(matches!(refused, ConnectError::NotTheContract(_)));
}

#[tokio::test]
async fn a_node_on_another_chain_is_refused_with_both_ids() {
    let node = Node::start();
    for id in [LOCAL_CHAIN_ID, 56] {
        node.set(|s| s.chain_id = id);
        let refused = connect(&node).await.unwrap_err();
        let (expected, node) = (params().chain_id, id);
        assert_eq!(refused, ConnectError::WrongChain { expected, node });
        assert!(refused.to_string().contains(&expected.to_string()));
        assert!(refused.to_string().contains(&node.to_string()));
    }
}

#[tokio::test]
async fn an_account_without_code_is_not_a_contract_and_no_data_is_not_unpaid() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    node.set(|s| s.no_code = true);
    let refused = connect(&node).await.unwrap_err();
    assert!(matches!(refused, ConnectError::NotTheContract(_)));
    let refused = chain.is_settled(&payout(&chain)).await;
    assert_eq!(refused, Err(SettleError::Answer));
    // `paymentOf`: a node that does not answer has not said "not paid".
    for text in ["limit exceeded", "execution reverted"] {
        node.set(|s| (s.no_code, s.refuse_read) = (false, Some(("0xf25a0a89", text))));
        let refused = chain.is_settled(&payout(&chain)).await;
        assert!(matches!(refused, Err(SettleError::Rpc(_))), "{text}");
    }
}

/// Such as the token's address, given in place of the contract's.
#[tokio::test]
async fn a_contract_that_reverts_when_asked_who_runs_it_is_not_the_settlement_contract() {
    let node = Node::start();
    let contract = DEPLOYMENT.rsplit(':').next().unwrap().parse().unwrap();
    // `owner()`, `settler()`, then `token()`: another contract can have an owner.
    for read in ["0x8da5cb5b", "0xab221a76", "0xfc0c546a"] {
        node.set(|s| s.refuse_read = Some((read, "execution reverted")));
        let refused = connect(&node).await.unwrap_err();
        assert_eq!(refused, ConnectError::NotTheContract(contract));

        // Any other refusal says nothing about the address.
        node.set(|s| s.refuse_read = Some((read, "limit exceeded")));
        let refused = connect(&node).await.unwrap_err();
        assert!(matches!(refused, ConnectError::Rpc(RpcError::Node { .. })));
    }
}

#[tokio::test]
async fn wrong_parameters_are_refused_before_any_request() {
    let _ = pay_core::tls::install_tls_provider();
    let node = Node::start();
    let mut other_chain = params();
    other_chain.chain_id = 56;
    let mut no_contract = params();
    no_contract.contract = None;
    let mut no_token = params();
    let key = secret(SETTLER_KEY);
    let refused = BscSettlement::connect(&other_chain, &node.url(), &key).await;
    assert!(matches!(refused, Err(ConnectError::ChainNotAllowed(_))));
    let refused = BscSettlement::connect(&no_contract, &node.url(), &key).await;
    assert_eq!(refused.unwrap_err(), ConnectError::NoContract);
    for token in [None, Some([0; 20])] {
        no_token.token = token;
        let refused = BscSettlement::connect(&no_token, &node.url(), &key).await;
        assert_eq!(refused.unwrap_err(), ConnectError::NoToken);
    }
    let refused = BscSettlement::connect(&params(), &node.url(), &secret("canary")).await;
    let refused = refused.unwrap_err();
    assert!(matches!(refused, ConnectError::Key(_)));
    assert!(!format!("{refused} {refused:?}").contains("canary"));
    assert_eq!(node.state().requests, Vec::<serde_json::Value>::new());
}

#[tokio::test]
async fn a_payout_of_another_deployment_is_refused_before_any_request() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    node.set(|s| s.requests.clear());
    let other_contract = chain.deployment().replace(":0x5", ":0x6");
    let other_chain = chain.deployment().replace("eip155:97", "eip155:31337");
    let lower_case = chain.deployment().to_lowercase();
    for deployment in [other_contract, other_chain, lower_case, String::new()] {
        assert_ne!(deployment, chain.deployment());
        let mut old = payout(&chain);
        old.deployment = deployment;
        // With a record handed in, a transaction may exist: the answer does not say there is none.
        let record = Attempt {
            tx: [7; 32],
            record: vec![1; 40],
        };
        for (earlier, known) in [(None, Earlier::None), (Some(&record), Earlier::Unknown)] {
            let refused = chain.settle(&old, earlier).await.unwrap_err();
            assert_eq!(refused.earlier, known);
            let reason = refused.reason;
            assert!(matches!(
                reason,
                Reason::Refused(SettleError::OtherDeployment { .. })
            ));
        }
        let refused = chain.is_settled(&old).await;
        assert!(matches!(refused, Err(SettleError::OtherDeployment { .. })));
    }
    assert_eq!(node.state().requests, Vec::<serde_json::Value>::new());
}

#[tokio::test]
async fn a_payout_that_would_revert_or_cost_too_much_is_not_sent() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();

    node.set(|s| s.revert = Some("0xb196a44a"));
    // The contract has a payment for the invoice: only its record says to whom.
    let refused = chain.settle(&payout(&chain), None).await;
    assert_eq!(refused, Err(not_sent(Reason::AskContract)));
    node.set(|s| s.revert = Some("0x00000000"));
    let refused = chain.settle(&payout(&chain), None).await.unwrap_err();
    // An error this crate has no name for can still be looked up.
    let Reason::Refused(error) = refused.reason else {
        panic!("{refused:?}");
    };
    assert!(error.to_string().contains("0x00000000"));
    assert!(matches!(error, SettleError::Rpc(RpcError::Node { .. })));
    // `cast sig 'ERC20InsufficientBalance(address,uint256,uint256)'`
    node.set(|s| s.revert = Some("0xe450d38c"));
    let refused = chain.settle(&payout(&chain), None).await.unwrap_err();
    let contract = DEPLOYMENT.rsplit(':').next().unwrap();
    let too_low = SettleError::FloatTooLow(contract.parse().unwrap());
    assert_eq!(refused, not_sent(Reason::Refused(too_low.clone())));
    let text = too_low.to_string();
    assert!(
        text.contains("too few tokens") && text.contains(contract),
        "{text}"
    );
    assert!(text.ends_with("check its balance, then send it more"));
    // A revert without data has no name to show, and is not taken for one of the above.
    node.set(|s| s.revert = Some("0x"));
    let refused = chain.settle(&payout(&chain), None).await.unwrap_err();
    let text = refused.error().unwrap().to_string();
    assert!(text.ends_with("execution reverted"));
    assert!(matches!(refused.reason, Reason::Refused(_)));

    for price in [0, 20_000_000_001] {
        node.set(|s| (s.revert, s.gas_price) = (None, price));
        let refused = chain.settle(&payout(&chain), None).await;
        let price = Reason::Refused(SettleError::GasPrice(price));
        assert_eq!(refused, Err(not_sent(price)));
    }
    assert_eq!(node.state().sent(), Vec::<String>::new());
}

/// A transaction signed below what the network takes is never included and holds its account
/// nonce, so a node that asks for less than 1 gwei gets 1 gwei.
#[tokio::test]
async fn the_price_is_the_nodes_between_the_floor_and_the_cap() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    // After `0x`, the list's prefix, its length and the account nonce: the price and its length.
    let prices = [
        (1, "843b9aca00"),
        (999_999_999, "843b9aca00"),
        (1_000_000_001, "843b9aca01"),
        (20_000_000_000, "8504a817c800"),
    ];
    for (at, (price, signed)) in prices.into_iter().enumerate() {
        node.set(|s| s.gas_price = price);
        let sent = pay(&chain, &named(&chain, &at.to_string())).await;
        assert_eq!(sent.note, None);
        let raw = node.state().sent().pop().unwrap();
        assert!(raw[8..].starts_with(signed), "{price}: {raw}");
    }
    assert_eq!(node.state().sent().len(), 4);
}

/// The bytes exist and may have left: the answer is the attempt, with what the node said.
#[tokio::test]
async fn a_send_the_node_refuses_is_still_an_attempt_and_is_not_sent_again_at_once() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    node.set(|s| s.fail_send = true);
    let first = pay(&chain, &payout(&chain)).await;
    assert!(matches!(
        first.note,
        Some(SettleError::Rpc(RpcError::Node { .. }))
    ));
    node.set(|s| s.fail_send = false);
    // Within the wait nothing goes out, by the memory or by the caller's record.
    for earlier in [None, Some(&first.attempt)] {
        let again = chain.settle(&payout(&chain), earlier).await.unwrap();
        assert_eq!((again.attempt.tx, again.note), (first.attempt.tx, None));
    }
    // `tests/guards.rs` moves the clock: after the wait the same bytes go again.
    assert_eq!(node.state().sent().len(), 1);
}

/// A node that already holds the bytes says so. That is what sending them again is for, and no
/// fault to note.
#[tokio::test]
async fn bytes_the_node_already_holds_are_sent_without_a_note() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let first = pay(&chain, &payout(&chain)).await.attempt;
    let restarted = connect(&node).await.unwrap();
    node.set(|s| s.already_known = true);
    let asked = payout(&restarted);
    let again = restarted.settle(&asked, Some(&first)).await.unwrap();
    assert_eq!((again.attempt, again.note), (first, None));
    assert_eq!(node.state().sent().len(), 2);
}

/// A new process has only the caller's record. It sends those bytes, and signs nothing: a record
/// with one thing changed is refused before any request leaves.
#[tokio::test]
async fn a_new_process_sends_the_recorded_bytes_and_refuses_a_record_that_is_not_its_own() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let first = pay(&chain, &payout(&chain)).await.attempt;
    let sent = node.state().sent();

    let restarted = connect(&node).await.unwrap();
    node.set(|s| s.requests.clear());
    let record = |change: &dyn Fn(&mut Vec<u8>)| {
        let mut record = first.record.clone();
        change(&mut record);
        record
    };
    // The head of the record (version, account nonce, price, gas limit), its length, and the
    // signed bytes behind it.
    let changed: [(&str, Vec<u8>); 12] = [
        ("empty", Vec::new()),
        ("version", record(&|r| r[0] = 2)),
        ("account nonce", record(&|r| r[8] ^= 1)),
        ("price", record(&|r| r[16] ^= 1)),
        ("price zero", record(&|r| r[9..17].fill(0))),
        ("price above the cap", record(&|r| r[9..17].fill(0xff))),
        ("gas limit", record(&|r| r[24] ^= 1)),
        ("head only", record(&|r| r.truncate(25))),
        ("cut", record(&|r| r.truncate(r.len() - 1))),
        ("longer", record(&|r| r.push(0))),
        ("signature", record(&|r| *r.last_mut().unwrap() ^= 1)),
        ("a signed byte", record(&|r| r[25 + 70] ^= 1)),
    ];
    for (what, record) in changed {
        assert_ne!(record, first.record, "{what}");
        let forged = Attempt {
            tx: first.tx,
            record,
        };
        let refused = chain_refuses(&restarted, &payout(&chain), &forged).await;
        assert!(refused, "{what}");
    }
    // The bytes of another payout, and this payout's bytes under another transaction id.
    let other = named(&chain, "nonce-2");
    assert!(chain_refuses(&restarted, &other, &first).await);
    let mut renamed = first.clone();
    renamed.tx[0] ^= 1;
    assert!(chain_refuses(&restarted, &payout(&chain), &renamed).await);
    assert_eq!(node.state().requests, Vec::<serde_json::Value>::new());

    let again = restarted.settle(&payout(&chain), Some(&first)).await;
    let again = again.unwrap();
    assert_eq!((again.attempt, again.note), (first, None));
    // The list was emptied after the first process: this is the new process's one send.
    assert_eq!((sent.len(), node.state().sent()), (1, sent));
}

async fn chain_refuses(
    chain: &BscSettlement,
    payout: &PayoutOf<BscSettlement>,
    record: &Attempt,
) -> bool {
    let unknown = NotSent {
        earlier: Earlier::Unknown,
        reason: Reason::Refused(SettleError::Record),
    };
    chain.settle(payout, Some(record)).await == Err(unknown)
}

/// The count in the final block passed the transaction's account nonce and the node has no receipt for it:
/// it can never be included. That call signs nothing; the next one asks the contract first, and
/// signs only when the contract does not know the invoice.
#[tokio::test]
async fn a_used_account_nonce_gets_a_new_signature_only_while_the_contract_is_not_paid() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let first = pay(&chain, &payout(&chain)).await.attempt;
    node.set(|s| (s.latest, s.pending) = (Some(1), Some(1)));
    let lost = chain.settle(&payout(&chain), None).await;
    let cannot = NotSent {
        earlier: Earlier::CannotLand,
        reason: Reason::AskContract,
    };
    assert_eq!(lost, Err(cannot));
    assert_eq!(node.state().sent().len(), 1);

    // The contract answers paid: no signature.
    node.set(|s| s.revert = Some("0xb196a44a"));
    let paid = chain.settle(&payout(&chain), None).await;
    assert_eq!(paid, Err(not_sent(Reason::AskContract)));
    assert_eq!(node.state().sent().len(), 1);

    node.set(|s| s.revert = None);
    let second = pay(&chain, &payout(&chain)).await;
    assert_eq!(second.note, None);
    assert_ne!(second.attempt.tx, first.tx);
    let sent = node.state().sent();
    // The account nonce 1, where the first had 0.
    assert_eq!((&sent[0][6..8], &sent[1][6..8]), ("80", "01"));
}

/// Both counts are read again after the price. A node that does not answer one of them has not said
/// that they stayed where they were, so the call gives no attempt and keeps none. A signature that
/// was made and thrown away would not show here.
#[tokio::test]
async fn a_count_that_cannot_be_read_again_gets_no_attempt() {
    for failing in ["latest", "pending"] {
        let node = Node::start();
        let chain = connect(&node).await.unwrap();
        node.set(|s| s.fail_count_after_price = Some(failing));
        let refused = chain.settle(&payout(&chain), None).await.unwrap_err();
        assert_eq!(refused.earlier, Earlier::None);
        let Reason::NoAnswer(error) = refused.reason else {
            panic!("{refused:?}");
        };
        assert!(matches!(error, SettleError::Rpc(RpcError::Node { .. })));
        // The call ended at that reading.
        let last = node.state().requests.pop().unwrap();
        assert_eq!(last["method"], "eth_getTransactionCount");
        assert_eq!(last["params"][1], failing);

        // Nothing holds the account nonce: another payout takes it.
        node.set(|s| s.fail_count_after_price = None);
        let other = pay(&chain, &named(&chain, "nonce-2")).await;
        assert_eq!(other.note, None);
        let sent = node.state().sent();
        assert_eq!((sent.len(), &sent[0][6..8]), (1, "80"));
    }
}

/// The node has no transaction of the first payout, which was only signed, or was sent and lost.
/// While the contract has no payment for its invoice, or gives no answer, it holds its account
/// nonce. Once the contract has one, to whomever it went, one that was only signed lets go: nobody has
/// its bytes. One that was sent may still be included, so it holds its account nonce until a final
/// block shows that used. This node never has a receipt: `tests/guards.rs` has one that the count does
/// not show.
#[tokio::test]
async fn only_a_payment_in_the_contract_frees_the_account_nonce_of_a_payout_the_node_lacks() {
    // `cast keccak` of the payee and the amount of `payout`, and another word.
    let as_asked = "6203dd68657862fa26bd7c4a12a3a2b3bbf2220be739d51860c5d12e036c38ec";
    let otherwise = "11".repeat(32);
    let held = Err(not_sent(Reason::Wait(SettleError::NumberHeld)));
    for (payment, state) in [
        (as_asked, PayoutState::PaidAsAsked),
        (otherwise.as_str(), PayoutState::PaidOtherwise),
    ] {
        for handed_in in [false, true] {
            let node = Node::start();
            let chain = connect(&node).await.unwrap();
            let (first, second) = (payout(&chain), named(&chain, "nonce-2"));
            let signed = chain.settle(&first, None).await.unwrap();
            if handed_in {
                let sent = chain.settle(&first, Some(&signed.attempt)).await;
                assert_eq!(sent.unwrap().note, None);
            }
            let before = node.state().sent().len();
            assert_eq!(before, usize::from(handed_in));
            // The node's pool is empty.
            node.set(|s| s.pending = Some(0));

            assert_eq!(chain.is_settled(&first).await, Ok(PayoutState::NotPaid));
            assert_eq!(chain.settle(&second, None).await, held, "{state:?}");
            node.set(|s| s.refuse_read = Some(("0xf25a0a89", "limit exceeded")));
            assert!(chain.is_settled(&first).await.is_err());
            assert_eq!(chain.settle(&second, None).await, held, "{state:?}");
            node.set(|s| (s.refuse_read, s.no_code) = (None, true));
            assert_eq!(chain.is_settled(&first).await, Err(SettleError::Answer));
            node.set(|s| s.no_code = false);
            assert_eq!(chain.settle(&second, None).await, held, "{state:?}");

            node.set(|s| s.payment = payment.to_owned());
            assert_eq!(chain.is_settled(&first).await, Ok(state));
            if handed_in {
                assert_eq!(chain.settle(&second, None).await, held, "{state:?}");
                node.set(|s| (s.latest, s.pending) = (Some(1), Some(1)));
                for method in ["eth_getTransactionCount", "eth_getTransactionReceipt"] {
                    node.set(|s| s.refuse = Some(method));
                    assert_eq!(chain.is_settled(&first).await, Ok(state));
                    node.set(|s| (s.refuse, s.pending) = (None, Some(0)));
                    node.set(|s| (s.latest, s.used) = (Some(0), Some(1)));
                    let refused = chain.settle(&second, None).await;
                    assert_eq!(refused, held, "{state:?} {method}");
                }
                assert_eq!(chain.is_settled(&first).await, Ok(state));
                node.set(|s| (s.latest, s.pending) = (Some(1), Some(1)));
            }
            assert_eq!(pay(&chain, &second).await.note, None, "{state:?}");
            let sent = node.state().sent();
            let number = ["80", "01"][usize::from(handed_in)];
            assert_eq!((sent.len(), &sent[before][6..8]), (before + 1, number));
            assert!(sent[before].contains(&hex::encode(second.nonce_hash)));
        }
    }
}

/// Rule F8: what leaves this crate in an answer prints no nonce hash, transaction id or signed byte.
#[tokio::test]
async fn an_answer_prints_nothing_of_the_transaction() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let sent = pay(&chain, &payout(&chain)).await;
    let raw = node.state().sent().pop().unwrap();
    let printed = format!("{sent:?} {:?} {chain:?}", sent.attempt);
    for secret in [
        hex::encode(sent.attempt.tx),
        hex::encode(payout(&chain).nonce_hash),
        raw[2..].to_owned(),
    ] {
        assert!(!printed.contains(&secret[..16]), "{printed}");
    }
    // The bytes as a list of numbers, which is how a derived `Debug` would print them.
    for bytes in [&sent.attempt.tx[..8], &sent.attempt.record[25..33]] {
        let listed = format!("{bytes:?}");
        assert!(
            !printed.contains(listed.trim_matches(['[', ']'])),
            "{printed}"
        );
    }
}

/// Account nonce 0, 1 gwei and 200000 gas, then the contract, no value and the calldata that
/// `cast calldata` gives for this payout. The trial runs as the settler, or the contract would refuse it.
#[tokio::test]
async fn the_transaction_calls_the_contract_with_the_payout_and_was_tried_first() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    pay(&chain, &payout(&chain)).await;
    let state = node.state();
    let mut calls = state.requests.iter().map(|r| &r["params"][0]);
    let trial = calls.find(|call| call.get("from").is_some()).unwrap();
    assert!(trial["from"]
        .as_str()
        .unwrap()
        .eq_ignore_ascii_case(&format!("0x{SETTLER}")));
    let contract = hex::encode(node::CONTRACT);
    let to = trial["to"].as_str().unwrap().to_lowercase();
    assert_eq!(to, format!("0x{contract}"));
    let data = "e3f048c99c6230254ac733f54ec47298f0a5ddaf93dc9efe6e05fb726dcb6faf10ddece2\
                0000000000000000000000000000000000000000000000000000000000000061\
                00000000000000000000000000000000000000000000000000000000000a11ce\
                0000000000000000000000000000000000000000000000000000000000000001";
    assert_eq!(trial["data"], format!("0x{data}"));
    assert_eq!(trial["gas"], "0x30d40");
    // After `0x`, the list's prefix and its length.
    let fields = format!("80843b9aca0083030d4094{contract}80b884{data}");
    let sent = state.sent();
    assert!(sent[0][6..].starts_with(&fields), "{sent:?}");
}

/// One of the two signs. The other waits until the first one's bytes are with the node, and then
/// signs on the next account nonce.
#[tokio::test(flavor = "multi_thread")]
async fn two_payouts_at_once_use_two_account_nonces() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let first = payout(&chain);
    let mut second = first.clone();
    second.nonce_hash = chain.nonce_hash("nonce-2");
    let (one, two) = tokio::join!(chain.settle(&first, None), chain.settle(&second, None));
    let held = Err(not_sent(Reason::Wait(SettleError::NumberHeld)));
    let (signed, waiting) = match (one, two) {
        (Ok(signed), waits) if waits == held => ((&first, signed), &second),
        (waits, Ok(signed)) if waits == held => ((&second, signed), &first),
        other => panic!("{other:?}"),
    };
    assert_eq!(node.state().sent().len(), 0);
    let sent = chain.settle(signed.0, Some(&signed.1.attempt)).await;
    assert_eq!(sent.unwrap().note, None);
    let other = pay(&chain, waiting).await;
    assert_ne!(other.attempt.tx, signed.1.attempt.tx);
    // 0xf8, one length byte, then the nonce: RLP writes 0 as 0x80.
    let sent = node.state().sent();
    let nonces: Vec<_> = sent.iter().map(|raw| &raw[6..8]).collect();
    assert_eq!(nonces, ["80", "01"]);
}

#[tokio::test]
async fn the_contracts_record_tells_who_was_paid_and_how_much() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let asked = payout(&chain);
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::NotPaid));
    // `cast keccak` of the payee and the amount, and below the one of `nonce-1` and the chain id.
    let paid = "6203dd68657862fa26bd7c4a12a3a2b3bbf2220be739d51860c5d12e036c38ec";
    node.set(|s| s.payment = paid.to_owned());
    assert_eq!(chain.is_settled(&asked).await, Ok(PayoutState::PaidAsAsked));
    let request = node.state().requests.pop().unwrap();
    let data = request["params"][0]["data"].as_str().unwrap();
    assert!(data.ends_with("8e5ab613a1a8eb0ee76cb61c828d361c56e9a2736c5cba37ae00f2d2a552bc86"));

    let mut other = asked.clone();
    other.amount = "2".parse().unwrap();
    assert_eq!(
        chain.is_settled(&other).await,
        Ok(PayoutState::PaidOtherwise)
    );
    // The whole word counts, its first byte and its last.
    for record in [paid.replace("6203", "6303"), paid.replace("38ec", "38ed")] {
        assert_ne!(record, paid);
        node.set(|s| s.payment = record);
        let state = chain.is_settled(&asked).await;
        assert_eq!(state, Ok(PayoutState::PaidOtherwise));
    }
    // The nonce is hashed as it is.
    for nonce in ["Nonce-1", "nonce-1 "] {
        assert_ne!(chain.nonce_hash(nonce), asked.nonce_hash);
    }
}
