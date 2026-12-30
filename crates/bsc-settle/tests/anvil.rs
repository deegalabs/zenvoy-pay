//! The adapter against the real contract on a local anvil. Needs `anvil`, `forge` and `cast` (the
//! version of `.github/ci/install-foundry.sh`) on the PATH, and the submodules of `contracts/`:
//!
//! `cargo test -p bsc-settle --test anvil -- --ignored --nocapture`

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod node;
mod scenario;

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use bsc_settle::{Address, BscSettlement, ConnectError, SettleError};
use node::{secret, OWNER, SETTLER, SETTLER_KEY};
use pay_core::params::{LOCAL_CHAIN_ID, TESTNET};
use pay_core::settlement::{
    Earlier, NotSent, Payout, PayoutOf, PayoutState, PayoutTxId, Reason, Receipt, Settlement,
};
use scenario::MERCHANT;

const CONTRACTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../contracts");
/// Account 0 of the published anvil mnemonic.
const OWNER_KEY: &str = "ac0974bec39a17e36ba4a6b4d238ff944bacb478cbed5efcae784d7bf4f2ff80";

struct Anvil {
    process: Child,
    url: String,
}

impl Drop for Anvil {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
    }
}

impl Anvil {
    fn start() -> Self {
        let mut process = Command::new("anvil")
            .args(["--port", "0"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("anvil: {e}"));
        let mut lines = BufReader::new(process.stdout.take().unwrap()).lines();
        let address = lines.find_map(|line| {
            let line = line.unwrap();
            line.strip_prefix("Listening on ").map(str::to_owned)
        });
        // Keeps the pipe open: anvil writes a line for each request.
        std::thread::spawn(move || lines.for_each(drop));
        let url = format!("http://{}", address.unwrap());
        Self { process, url }
    }

    /// Runs a Foundry tool against this node and returns what it prints.
    fn run(&self, tool: &str, args: &[&str]) -> String {
        let out = Command::new(tool)
            .args(args)
            .env("ETH_RPC_URL", &self.url)
            .current_dir(CONTRACTS)
            .output()
            .unwrap_or_else(|e| panic!("{tool}: {e}"));
        let error = String::from_utf8_lossy(&out.stderr);
        assert!(out.status.success(), "{tool} {args:?}: {error}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    /// Deploys as the owner, whose account anvil has unlocked.
    fn deploy(&self, contract: &str, args: &[&str]) -> String {
        let target = format!("src/{contract}.sol:{contract}");
        let mut all = vec!["create", &target, "--broadcast", "--json"];
        all.extend(["--unlocked", "--from", OWNER, "--constructor-args"]);
        all.extend(args);
        let out = self.run("forge", &all);
        let json = &out[out.find('{').unwrap()..];
        let json: serde_json::Value = serde_json::from_str(json).unwrap();
        json["deployedTo"].as_str().unwrap().to_owned()
    }

    fn send(&self, contract: &str, call: &[&str]) {
        let mut all = vec!["send", "--unlocked", "--from", OWNER, contract];
        all.extend(call);
        self.run("cast", &all);
    }
}

/// The real contract, for the steps that the fake runs too.
struct OnAnvil<'a> {
    anvil: &'a Anvil,
    adapter: BscSettlement,
    token: String,
    contract: String,
}

impl OnAnvil<'_> {
    fn owner(&self, call: &[&str]) {
        self.anvil.send(&self.contract, call);
    }

    fn rpc(&self, args: &[&str]) {
        self.anvil.run("cast", &[&["rpc"], args].concat());
    }
}

impl scenario::Contract for OnAnvil<'_> {
    type Adapter = BscSettlement;

    fn adapter(&self) -> &BscSettlement {
        &self.adapter
    }

    fn address(&self) -> Address {
        self.contract.parse().unwrap()
    }

    fn register(&self, merchant: Address) {
        self.owner(&["registerMerchant(address)", &merchant.to_string()]);
    }

    fn remove(&self, merchant: Address) {
        self.owner(&["removeMerchant(address)", &merchant.to_string()]);
    }

    fn set_daily_cap(&self, cap: u128) {
        self.owner(&["setDailyCap(uint256)", &cap.to_string()]);
    }

    fn pause(&self) {
        self.owner(&["pause()"]);
    }

    fn unpause(&self) {
        self.owner(&["unpause()"]);
    }

    fn add_float(&self, units: u128) {
        let transfer = "transfer(address,uint256)";
        let call = [transfer, &self.contract, &units.to_string()];
        self.anvil.send(&self.token, &call);
    }

    fn next_day(&self) {
        const DAY: u64 = 24 * 60 * 60;
        let block = ["block", "latest", "--field", "timestamp"];
        let now: u64 = self.anvil.run("cast", &block).parse().unwrap();
        let next = ((now / DAY + 1) * DAY).to_string();
        self.rpc(&["evm_setNextBlockTimestamp", &next]);
        self.rpc(&["evm_mine"]);
    }

    fn hold(&self) {
        self.rpc(&["evm_setAutomine", "false"]);
    }

    fn mine(&self) {
        self.rpc(&["evm_mine"]);
        self.rpc(&["evm_setAutomine", "true"]);
    }

    /// The key is the published one of anvil's account 1, which holds nothing outside this node.
    fn send_outside(&self, payout: &PayoutOf<BscSettlement>) -> PayoutTxId {
        let settler = format!("0x{SETTLER}");
        let count = ["nonce", "--block", "pending", &settler];
        let count = self.anvil.run("cast", &count);
        let nonce_hash = format!("0x{}", hex::encode(payout.nonce_hash));
        let (payee, amount) = (payout.payee.to_string(), payout.amount.to_string());
        let id = LOCAL_CHAIN_ID.to_string();
        let mut call = vec!["send", "--async", "--private-key", SETTLER_KEY];
        call.extend(["--nonce", &count, "--gas-limit", "200000", &self.contract]);
        call.push("settle(bytes32,uint256,address,uint256)");
        call.extend([nonce_hash.as_str(), &id, &payee, &amount]);
        let hash = self.anvil.run("cast", &call);
        let mut tx = [0; 32];
        hex::decode_to_slice(hash.trim_start_matches("0x"), &mut tx).unwrap();
        tx
    }
}

fn address_bytes(address: &str) -> [u8; 20] {
    let mut bytes = [0; 20];
    hex::decode_to_slice(&address[2..], &mut bytes).unwrap();
    bytes
}

fn payout(chain: &BscSettlement, nonce: &str) -> PayoutOf<BscSettlement> {
    Payout {
        deployment: chain.deployment().to_owned(),
        nonce_hash: chain.nonce_hash(nonce),
        payee: MERCHANT.parse().unwrap(),
        amount: "5000000000000000000".parse().unwrap(),
    }
}

/// Anvil answers a sent transaction before it is in a block.
async fn mined(chain: &BscSettlement, tx: PayoutTxId) -> Receipt {
    for _ in 0..100 {
        if let Some(receipt) = chain.receipt(tx).await.unwrap() {
            return receipt;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("no receipt after 5 seconds");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Foundry; run by the settlement job of the CI workflow"]
async fn a_payout_is_signed_by_the_settler_and_paid_once() {
    pay_core::tls::install_tls_provider().unwrap();
    let anvil = Anvil::start();
    let token = anvil.deploy("MockStablecoin", &["1000000000000000000000"]);
    let cap = "100000000000000000000";
    let contract = anvil.deploy("Settlement", &[&token, SETTLER, OWNER, cap]);
    anvil.send(&contract, &["registerMerchant(address)", MERCHANT]);

    let mut params = TESTNET.settlement;
    params.contract = Some(address_bytes(&contract));
    let url = secret(&anvil.url);
    let key = secret(SETTLER_KEY);
    let refused = BscSettlement::connect(&params, &url, &key).await;
    assert!(matches!(refused, Err(ConnectError::WrongChain { .. })));
    params.chain_id = LOCAL_CHAIN_ID;
    let refused = BscSettlement::connect(&params, &url, &key).await;
    assert!(matches!(refused, Err(ConnectError::WrongToken { .. })));
    params.token = Some(address_bytes(&token));
    let refused = BscSettlement::connect(&params, &url, &secret(OWNER_KEY)).await;
    assert!(matches!(refused, Err(ConnectError::SettlerIsOwner(_))));
    let chain = BscSettlement::connect(&params, &url, &key).await.unwrap();

    let mut the_token = params;
    the_token.contract = Some(address_bytes(&token));
    let refused = BscSettlement::connect(&the_token, &url, &key).await;
    assert!(matches!(refused, Err(ConnectError::NotTheContract(_))));

    let first = payout(&chain, "nonce-1");
    let refused = chain.settle(&first, None).await.unwrap_err();
    let empty = SettleError::FloatTooLow(contract.parse().unwrap());
    assert_eq!(refused.reason, Reason::Refused(empty));
    anvil.send(&token, &["transfer(address,uint256)", &contract, cap]);
    assert_eq!(chain.is_settled(&first).await, Ok(PayoutState::NotPaid));
    // The call that signs gives the node nothing: the transaction is unknown there.
    let signed = chain.settle(&first, None).await.unwrap();
    let tx = signed.attempt.tx;
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(chain.receipt(tx).await, Ok(None));
    assert_eq!(chain.is_settled(&first).await, Ok(PayoutState::NotPaid));
    let sent = chain.settle(&first, Some(&signed.attempt)).await.unwrap();
    assert_eq!((sent.attempt.tx, sent.note), (tx, None));
    assert!(mined(&chain, tx).await.succeeded);
    assert_eq!(chain.is_settled(&first).await, Ok(PayoutState::PaidAsAsked));

    let hash = format!("0x{}", hex::encode(tx));
    let raw = anvil.run("cast", &["tx", &hash, "--raw"]);
    let decoded = Command::new("cast")
        .args(["decode-transaction", &raw])
        .output()
        .unwrap();
    let decoded: serde_json::Value = serde_json::from_slice(&decoded.stdout).unwrap();
    let signer = decoded["signer"].as_str().unwrap().to_lowercase();
    println!("transaction {hash}\nsigner {signer}");
    assert_eq!(signer, format!("0x{SETTLER}"));

    let nonce_hash = format!("0x{}", hex::encode(first.nonce_hash));
    let id = LOCAL_CHAIN_ID.to_string();
    let call = [
        "call",
        &contract,
        "invoiceKey(bytes32,uint256)(bytes32)",
        &nonce_hash,
        &id,
    ];
    let invoice_key = anvil.run("cast", &call);
    let call = ["call", &contract, "settled(bytes32)(bool)", &invoice_key];
    let settled = anvil.run("cast", &call);
    println!("settled({invoice_key}) {settled}");
    let ours = chain.invoice_key(&first.nonce_hash);
    assert_eq!(invoice_key, format!("0x{}", hex::encode(ours)));
    assert_eq!(settled, "true");
    let call = ["call", &token, "balanceOf(address)(uint256)", MERCHANT];
    assert!(anvil.run("cast", &call).starts_with("5000000000000000000"));

    // The first payout of the contract to a merchant without tokens writes the most storage. A
    // third of the limit stays free, for a node that counts gas differently.
    let gas: u64 = anvil
        .run("cast", &["receipt", &hash, "gasUsed"])
        .parse()
        .unwrap();
    let limit = decoded["gas"].as_str().unwrap().trim_start_matches("0x");
    let limit = u64::from_str_radix(limit, 16).unwrap();
    println!("gas used {gas} of {limit}");
    assert!(gas <= limit / 3 * 2);

    let refused = chain.settle(&first, None).await;
    let ask = NotSent {
        earlier: Earlier::None,
        reason: Reason::AskContract,
    };
    assert_eq!(refused, Err(ask));
    let (second, third) = (payout(&chain, "nonce-2"), payout(&chain, "nonce-3"));
    // At once, one of the two signs and the other waits for that one's bytes to be with the node.
    let (two, three) = tokio::join!(chain.settle(&second, None), chain.settle(&third, None));
    assert!(two.is_ok() != three.is_ok(), "{two:?} {three:?}");
    for payout in [&second, &third] {
        let sent = scenario::pay(&chain, payout).await;
        assert!(mined(&chain, sent.attempt.tx).await.succeeded);
    }

    let cap = scenario::DAILY_CAP.to_string();
    let contract = anvil.deploy("Settlement", &[&token, SETTLER, OWNER, &cap]);
    params.contract = Some(address_bytes(&contract));
    let adapter = BscSettlement::connect(&params, &url, &key).await.unwrap();
    let anvil = &anvil;
    scenario::run(&OnAnvil {
        anvil,
        adapter,
        token,
        contract,
    })
    .await;
}
