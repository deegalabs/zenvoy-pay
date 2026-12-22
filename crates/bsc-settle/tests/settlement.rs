//! The adapter against a node on this machine: what it refuses, and what it asks before it signs.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod node;

use bsc_settle::{BscSettlement, ConnectError, RpcError, SettleError};
use node::{params, secret, Node, OWNER, SETTLER, SETTLER_KEY};
use pay_core::params::LOCAL_CHAIN_ID;
use pay_core::settlement::{Payout, PayoutOf, PayoutState, Settlement};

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
        let refused = chain.settle(&old).await;
        assert!(matches!(refused, Err(SettleError::OtherDeployment { .. })));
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
    let refused = chain.settle(&payout(&chain)).await;
    assert_eq!(refused, Err(SettleError::Refused("AlreadySettled")));
    node.set(|s| s.revert = Some("0x00000000"));
    let refused = chain.settle(&payout(&chain)).await;
    // An error this crate has no name for can still be looked up.
    assert!(refused
        .as_ref()
        .unwrap_err()
        .to_string()
        .contains("0x00000000"));
    let node_error = |e| matches!(e, Err(SettleError::Rpc(RpcError::Node { .. })));
    assert!(node_error(refused));
    // `cast sig 'ERC20InsufficientBalance(address,uint256,uint256)'`
    node.set(|s| s.revert = Some("0xe450d38c"));
    let refused = chain.settle(&payout(&chain)).await.unwrap_err();
    let contract = DEPLOYMENT.rsplit(':').next().unwrap();
    assert_eq!(refused, SettleError::FloatTooLow(contract.parse().unwrap()));
    let text = refused.to_string();
    assert!(
        text.contains("too few tokens") && text.contains(contract),
        "{text}"
    );
    assert!(text.ends_with("check its balance, then send it more"));
    // A revert without data has no name to show, and is not taken for one of the above.
    node.set(|s| s.revert = Some("0x"));
    let refused = chain.settle(&payout(&chain)).await.unwrap_err();
    assert!(refused.to_string().ends_with("execution reverted"));

    for price in [0, 20_000_000_001] {
        node.set(|s| (s.revert, s.gas_price) = (None, price));
        let refused = chain.settle(&payout(&chain)).await;
        assert_eq!(refused, Err(SettleError::GasPrice(price)));
    }
    assert_eq!(node.state().sent(), Vec::<String>::new());

    for price in [1, 20_000_000_000] {
        node.set(|s| s.gas_price = price);
        chain.settle(&payout(&chain)).await.unwrap();
    }
    assert_eq!(node.state().sent().len(), 2);

    node.set(|s| s.fail_send = true);
    assert!(node_error(chain.settle(&payout(&chain)).await));
}

/// Account nonce 0, 1 gwei and 200000 gas, then the contract, no value and the calldata that
/// `cast calldata` gives for this payout. The trial runs as the settler, or the contract would refuse it.
#[tokio::test]
async fn the_transaction_calls_the_contract_with_the_payout_and_was_tried_first() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    chain.settle(&payout(&chain)).await.unwrap();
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

#[tokio::test(flavor = "multi_thread")]
async fn two_payouts_at_once_use_two_account_nonces() {
    let node = Node::start();
    let chain = connect(&node).await.unwrap();
    let first = payout(&chain);
    let mut second = first.clone();
    second.nonce_hash = chain.nonce_hash("nonce-2");
    let (one, two) = tokio::join!(chain.settle(&first), chain.settle(&second));
    assert_ne!(one.unwrap(), two.unwrap());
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
