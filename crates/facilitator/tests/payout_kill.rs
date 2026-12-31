//! A payout worker that is killed around a send, against the real contract on a local anvil. Needs
//! `anvil`, `forge` and `cast` on the PATH, and the submodules of `contracts/`:
//!
//! `cargo test -p facilitator --test payout_kill -- --ignored --nocapture`

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

#[path = "../../bsc-settle/tests/foundry/mod.rs"]
mod foundry;
#[path = "../../bsc-settle/tests/node/mod.rs"]
mod node;
mod world;

use std::convert::Infallible;
use std::io::{BufRead, BufReader};
use std::os::unix::process::ExitStatusExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use bsc_settle::{Address, BscSettlement, SettleError, TokenAmount};
use facilitator::db::Db;
use facilitator::invoice::{by_nonce, IssuedAt};
use facilitator::payout::{Config, Sources, Worker};
use foundry::Anvil;
use node::{secret, OWNER, SETTLER, SETTLER_KEY};
use pay_core::datadir::DataDir;
use pay_core::invoice::State;
use pay_core::params::{SettlementParams, LOCAL_CHAIN_ID, TESTNET};
use pay_core::settlement::{
    Attempt, PayoutOf, PayoutState, PayoutTxId, Receipt, Settled, Settlement,
};
use world::support::{blocks, Feed, TestTransaction, HEIGHT};
use world::{pay, seed, world, Said, Source, AMOUNT, NOW_MS};
use zcash_watch::{Found, Place};

/// The transactions of an empty block.
const NONE: &[&TestTransaction] = &[];

/// The merchant of the invoices.
const MERCHANT: &str = "0x00000000000000000000000000000000000A11cE";

/// Where the child stops and says so, and what happens before the next process starts. At the first two
/// points nothing has left the process.
const CASES: [(&str, Then); 5] = [
    ("after the signature", Then::Nothing),
    ("before the send", Then::Nothing),
    ("after the send", Then::Nothing),
    ("after the send", Then::Dropped),
    ("after the send", Then::Paused),
];

#[derive(Debug, Clone, Copy, PartialEq)]
enum Then {
    Nothing,
    /// The node forgets what was sent.
    Dropped,
    /// The contract is paused until the block that includes it.
    Paused,
}

/// The adapter, which goes no further than a point.
struct StopsAt {
    adapter: BscSettlement,
    point: String,
}

impl StopsAt {
    // The parent reads this line.
    #[allow(clippy::print_stdout)]
    async fn reach(&self, point: &str) {
        if self.point == point {
            println!("reached: {point}");
            std::future::pending::<()>().await;
        }
    }
}

impl Settlement for StopsAt {
    type Payee = Address;
    type Amount = TokenAmount;
    type Error = SettleError;

    fn deployment(&self) -> &str {
        self.adapter.deployment()
    }

    fn nonce_hash(&self, nonce: &str) -> [u8; 32] {
        self.adapter.nonce_hash(nonce)
    }

    fn invoice_key(&self, nonce_hash: &[u8; 32]) -> [u8; 32] {
        self.adapter.invoice_key(nonce_hash)
    }

    async fn settle(&self, payout: &PayoutOf<Self>, earlier: Option<&Attempt>) -> Settled<Self> {
        if earlier.is_some() {
            self.reach("before the send").await;
        }
        let answer = self.adapter.settle(payout, earlier).await;
        assert!(answer.is_ok(), "{answer:?}");
        let point = match earlier {
            None => "after the signature",
            Some(_) => "after the send",
        };
        self.reach(point).await;
        answer
    }

    async fn is_settled(&self, payout: &PayoutOf<Self>) -> Result<PayoutState, SettleError> {
        self.adapter.is_settled(payout).await
    }

    async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, SettleError> {
        self.adapter.receipt(tx).await
    }
}

fn params(contract: &str, token: &str) -> SettlementParams {
    let bytes = |address: &str| {
        let mut bytes = [0; 20];
        hex::decode_to_slice(&address[2..], &mut bytes).unwrap();
        Some(bytes)
    };
    let mut params = TESTNET.settlement;
    params.chain_id = LOCAL_CHAIN_ID;
    params.contract = bytes(contract);
    params.token = bytes(token);
    params
}

async fn adapter(url: &str, contract: &str, token: &str) -> BscSettlement {
    let (url, key) = (secret(url), secret(SETTLER_KEY));
    let params = params(contract, token);
    BscSettlement::connect(&params, &url, &key).await.unwrap()
}

type Paying<S> = Worker<S, Source, Said>;

/// Two sources that both have the tip `HEIGHT + 3` and know the transactions a test sets.
fn worker<S: Settlement>(settlement: S, dir: &Arc<DataDir>, paid: &Paid) -> Paying<S> {
    let source = |_: &str| Ok::<_, Infallible>(source(paid));
    let config = Config {
        params: TESTNET,
        settlement,
        sources: Sources::connect("https://one.example", "https://two.example", source).unwrap(),
        wallet: Said {
            accounts: [(0, (seed(0), HEIGHT))].into(),
            ..Said::default()
        },
        clock: Box::new(|| NOW_MS.unsigned_abs()),
    };
    Worker::new(Arc::new(config), Db::open(dir).unwrap(), ready())
}

/// The watcher is ready for as long as the test runs.
fn ready() -> tokio::sync::watch::Receiver<bool> {
    static READY: OnceLock<tokio::sync::watch::Sender<bool>> = OnceLock::new();
    let ready = READY.get_or_init(|| tokio::sync::watch::channel(true).0);
    ready.subscribe()
}

/// The customer's transaction: its id and its bytes.
type Paid = ([u8; 32], Vec<u8>);

fn source((txid, bytes): &Paid) -> Source {
    let mut source = Source::of(Feed::of(&blocks(HEIGHT, &[NONE; 5])));
    source.feed.tip = HEIGHT + 3;
    let (bytes, place) = (bytes.clone(), Place::Mined(HEIGHT + 1));
    source.answer(*txid, Ok(Some(Found { bytes, place })));
    source
}

/// The process that is killed. The test below starts it, with the invoice in `SETTLING`.
#[tokio::test]
#[ignore = "started by the test of this file"]
async fn the_child() {
    let var = |name: &str| std::env::var(name).ok();
    let Some(point) = var("PAYOUT_KILL_POINT") else {
        return;
    };
    pay_core::tls::install_tls_provider().unwrap();
    let [dir, url, contract, token] = ["DIR", "URL", "CONTRACT", "TOKEN"]
        .map(|name| var(&format!("PAYOUT_KILL_{name}")).unwrap());
    let adapter = adapter(&url, &contract, &token).await;
    let dir = Arc::new(DataDir::open(Path::new(&dir)).unwrap());
    let read = |name: &str| hex::decode(var(name).unwrap()).unwrap();
    let paid = (
        read("PAYOUT_KILL_PAID_ID").try_into().unwrap(),
        read("PAYOUT_KILL_PAID"),
    );
    let mut worker = worker(StopsAt { adapter, point }, &dir, &paid);
    for _ in 0..3 {
        worker.round().await.unwrap();
    }
    panic!("the point was not reached");
}

/// Starts the child on these files and kills it with SIGKILL once it is at the point.
fn kill_at(point: &str, dir: &Path, anvil: &Anvil, contract: &str, token: &str, paid: &Paid) {
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "the_child", "--ignored", "--nocapture"])
        .env("PAYOUT_KILL_POINT", point)
        .env("PAYOUT_KILL_DIR", dir)
        .env("PAYOUT_KILL_URL", &anvil.url)
        .env("PAYOUT_KILL_CONTRACT", contract)
        .env("PAYOUT_KILL_TOKEN", token)
        .env("PAYOUT_KILL_PAID_ID", hex::encode(paid.0))
        .env("PAYOUT_KILL_PAID", hex::encode(&paid.1))
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let reached = lines.any(|line| line.unwrap().contains(&format!("reached: {point}")));
    child.kill().unwrap();
    let status = child.wait().unwrap();
    assert!(reached, "{point}: {status}");
    assert_eq!(status.signal(), Some(9), "{point}");
}

/// #147: whenever the process dies, the next one pays the invoice with one transaction.
#[tokio::test]
#[ignore = "needs Foundry"]
async fn a_worker_killed_around_a_send_is_followed_by_one_payment() {
    pay_core::tls::install_tls_provider().unwrap();
    let anvil = Anvil::start();
    let token = anvil.deploy("MockStablecoin", &["1000000000000000000000"]);
    let cap = "100000000000000000000";
    let contract = anvil.deploy("Settlement", &[&token, SETTLER, OWNER, cap]);
    anvil.send(&contract, &["registerMerchant(address)", MERCHANT]);
    anvil.send(&token, &["transfer(address,uint256)", &contract, cap]);
    let rpc = |args: &[&str]| anvil.run("cast", &[&["rpc"], args].concat());
    let settler = format!("0x{SETTLER}");
    let count = |block: &str| -> u32 {
        let count = anvil.run("cast", &["nonce", "--block", block, &settler]);
        count.parse().unwrap()
    };

    for ((point, then), paid_before) in CASES.into_iter().zip(0..) {
        let mut world = world();
        let chain = adapter(&anvil.url, &contract, &token).await;
        let invoice = world.issue_on(
            &chain,
            0,
            IssuedAt {
                height: HEIGHT,
                now_ms: 0,
            },
        );
        let paid = pay(&invoice, AMOUNT);
        world.mine(&paid, HEIGHT + 1);
        world.step_at(HEIGHT + 3).await;
        let paid = (paid.txid, paid.bytes);
        let mut queues = worker(chain, &world.dir, &paid);
        queues.round().await.unwrap();
        assert_eq!(world.state(&invoice), State::Settling);
        // The directory is locked while anything here holds it.
        drop(queues);
        let world::World { tmp, dir, db, .. } = world;
        drop((dir, db));

        rpc(&["evm_setAutomine", "false"]);
        kill_at(point, tmp.path(), &anvil, &contract, &token, &paid);
        let was_sent = point == "after the send";
        assert_eq!(count("pending") - count("latest"), u32::from(was_sent));
        // The owner's own call needs a block, and that block would include what was sent. The flag is
        // the byte after the pending owner, who is nobody.
        let set_paused = |is: bool| {
            let slot = format!("0x{:0>24}{}", u8::from(is), "0".repeat(40));
            rpc(&["anvil_setStorageAt", &contract, "0x1", &slot]);
            let paused = anvil.run("cast", &["call", &contract, "paused()(bool)"]);
            assert_eq!(paused, is.to_string());
        };
        if then == Then::Paused {
            set_paused(true);
        }
        if then == Then::Dropped {
            rpc(&["anvil_dropAllTransactions"]);
            assert_eq!(count("pending"), count("latest"));
        }

        let dir = Arc::new(DataDir::open(tmp.path()).unwrap());
        let chain = adapter(&anvil.url, &contract, &token).await;
        let mut worker = worker(chain, &dir, &paid);
        for _ in 0..3 {
            worker.round().await.unwrap();
        }
        let state = || {
            let db = Db::open(&dir).unwrap();
            by_nonce(&db, &invoice.nonce).unwrap().unwrap().state
        };
        assert_eq!(state(), State::Settling, "{point}");
        assert_eq!(count("pending") - count("latest"), 1, "{point}");

        if then == Then::Paused {
            set_paused(false);
        }
        rpc(&["evm_mine"]);
        rpc(&["evm_setAutomine", "true"]);
        // In a block that is not final yet.
        worker.round().await.unwrap();
        assert_eq!(state(), State::Settling, "{point}");
        anvil.finalize();
        worker.round().await.unwrap();
        tokio::time::pause();
        tokio::time::advance(Duration::from_secs(30)).await;
        tokio::time::resume();
        worker.round().await.unwrap();
        assert_eq!(state(), State::Settled, "{point}");

        // One transaction of the settler and one event for each invoice.
        assert_eq!(count("latest"), paid_before + 1, "{point}");
        let event = "Settled(bytes32 indexed,address indexed,uint256)";
        let key = format!("0x{}", hex::encode(invoice.invoice_key));
        let logs = [
            "logs",
            "--from-block",
            "0",
            "--address",
            &contract,
            "--json",
        ];
        let logs = anvil.run("cast", &[&logs[..], &[event, &key]].concat());
        let logs: serde_json::Value = serde_json::from_str(&logs).unwrap();
        assert_eq!(logs.as_array().unwrap().len(), 1, "{point}");
        println!("killed {point}, then {then:?}: one payment");
    }
}
