//! A node and a contract on this machine, as far as the adapter can see them.

// Each test binary uses a part of this file.
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pay_core::params::{SettlementParams, TESTNET};
use pay_core::secrets::Secret;
use serde_json::{json, Value};

/// Accounts 0 and 1 of the published anvil mnemonic.
pub const OWNER: &str = "f39fd6e51aad88f6f4ce6ab8827279cfffb92266";
pub const SETTLER: &str = "70997970c51812dc3a010c7d01b50e0d17dc79c8";
pub const SETTLER_KEY: &str = "59c6995e998f97a5a0044966f0945389dc9e86dae88c7a8412f4603b6b78690d";
pub const CONTRACT: [u8; 20] = [0x5e; 20];
pub const TOKEN: [u8; 20] = [0x70; 20];

/// The hash of the block the node calls final.
const FINAL: &str = "0x4444444444444444444444444444444444444444444444444444444444444444";

/// What the node answers. Change it through [`Node::set`].
#[derive(Clone)]
pub struct State {
    pub chain_id: u64,
    pub owner: String,
    pub settler: String,
    pub token: String,
    /// `paymentOf` of every invoice.
    pub payment: String,
    pub gas_price: u64,
    /// Selector of the error that `settle` reverts with.
    pub revert: Option<&'static str>,
    pub fail_send: bool,
    /// Answers every transaction as one the node already holds.
    pub already_known: bool,
    /// The settler's count in blocks, when it is not the number of transactions sent.
    pub latest: Option<u64>,
    /// The settler's count in the final block, when it is not `latest`.
    pub used: Option<u64>,
    /// The settler's count with the pool.
    pub pending: Option<u64>,
    /// Refuses the count of this block, `latest` or `pending`, once the gas price was asked.
    pub fail_count_after_price: Option<&'static str>,
    /// Refuses every request of this method.
    pub refuse: Option<&'static str>,
    /// Answers every read of the contract with no data, as an account without code does.
    pub no_code: bool,
    /// Refuses the reads with this selector, with this text.
    pub refuse_read: Option<(&'static str, &'static str)>,
    /// What it answers for a receipt: see [`receipt`]. Without one, no transaction is in a block.
    pub receipt: Value,
    /// The height of the block the node calls final.
    pub final_height: u64,
    /// That height, and the receipt, once a receipt was asked for: the chain goes on.
    pub after_receipt: Option<(u64, Value)>,
    pub requests: Vec<Value>,
}

impl State {
    /// The raw transactions the node was given.
    pub fn sent(&self) -> Vec<String> {
        let sent = self.requests.iter();
        sent.filter(|r| r["method"] == "eth_sendRawTransaction")
            .map(|r| r["params"][0].as_str().unwrap().to_owned())
            .collect()
    }
}

pub struct Node {
    address: SocketAddr,
    state: Arc<Mutex<State>>,
}

fn word(hex: &str) -> Value {
    json!(format!("0x{hex:0>64}"))
}

impl Node {
    pub fn start() -> Self {
        let state = Arc::new(Mutex::new(State {
            chain_id: TESTNET.settlement.chain_id,
            owner: OWNER.to_owned(),
            settler: SETTLER.to_owned(),
            token: hex::encode(TOKEN),
            payment: String::new(),
            gas_price: 1_000_000_000,
            revert: None,
            fail_send: false,
            already_known: false,
            latest: None,
            used: None,
            pending: None,
            fail_count_after_price: None,
            refuse: None,
            no_code: false,
            refuse_read: None,
            receipt: Value::Null,
            final_height: 0x10,
            after_receipt: None,
            requests: Vec::new(),
        }));
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::clone(&state);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let shared = Arc::clone(&shared);
                std::thread::spawn(move || serve(stream.unwrap(), &shared));
            }
        });
        Self { address, state }
    }

    pub fn set(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state.lock().unwrap());
    }

    pub fn state(&self) -> State {
        self.state.lock().unwrap().clone()
    }

    pub fn url(&self) -> Secret {
        secret(&format!("http://{}", self.address))
    }
}

fn serve(stream: TcpStream, state: &Mutex<State>) {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        if line.trim().is_empty() {
            break;
        }
        if let Some(value) = line.to_lowercase().strip_prefix("content-length:") {
            length = value.trim().parse().unwrap();
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let request: Value = serde_json::from_slice(&body).unwrap();
    let mut answer = json!({ "jsonrpc": "2.0", "id": request["id"] });
    match reply(request, state) {
        Ok(result) => answer["result"] = result,
        Err(error) => answer["error"] = error,
    }
    let body = answer.to_string();
    let head = format!("content-length: {}\r\nconnection: close", body.len());
    write!(reader.get_mut(), "HTTP/1.1 200 OK\r\n{head}\r\n\r\n{body}").unwrap();
}

fn reply(request: Value, state: &Mutex<State>) -> Result<Value, Value> {
    if request["method"] == "eth_sendRawTransaction" {
        // Long enough for a second payout to read the account nonce, if nothing holds it back.
        std::thread::sleep(Duration::from_millis(100));
    }
    let mut state = state.lock().unwrap();
    state.requests.push(request.clone());
    match request["method"].as_str().unwrap() {
        method if state.refuse == Some(method) => {
            Err(json!({ "code": -32000, "message": "limit exceeded" }))
        }
        "eth_chainId" => Ok(json!(format!("{:#x}", state.chain_id))),
        "eth_getBlockByNumber" => {
            assert_eq!(request["params"], json!(["finalized", false]));
            let number = format!("{:#x}", state.final_height);
            Ok(json!({ "number": number, "hash": FINAL }))
        }
        "eth_gasPrice" => Ok(json!(format!("{:#x}", state.gas_price))),
        "eth_getTransactionCount"
            if state
                .fail_count_after_price
                .is_some_and(|block| request["params"][1] == block)
                && state.requests.iter().any(|r| r["method"] == "eth_gasPrice") =>
        {
            Err(json!({ "code": -32000, "message": "limit exceeded" }))
        }
        "eth_getTransactionCount" => {
            // Nothing is ever in a block here; the pool keeps each transaction once.
            let mut pool = state.sent();
            pool.sort();
            pool.dedup();
            let latest = state.latest.unwrap_or(0);
            let count = match request["params"][1].as_str() {
                Some("latest") => latest,
                Some("pending") => state.pending.unwrap_or(pool.len() as u64),
                _ => {
                    assert_eq!(request["params"][1], json!({ "blockHash": FINAL }));
                    state.used.unwrap_or(latest)
                }
            };
            Ok(json!(format!("{count:#x}")))
        }
        "eth_getTransactionReceipt" => {
            let receipt = state.receipt.clone();
            if let Some((height, next)) = state.after_receipt.take() {
                state.final_height = height;
                state.receipt = next;
            }
            Ok(receipt)
        }
        "eth_sendRawTransaction" if state.fail_send => {
            Err(json!({ "code": -32000, "message": "lost" }))
        }
        "eth_sendRawTransaction" if state.already_known => {
            Err(json!({ "code": -32000, "message": "already known" }))
        }
        "eth_sendRawTransaction" => Ok(word("77")),
        "eth_call" if state.no_code => Ok(json!("0x")),
        "eth_call" => match &request["params"][0]["data"].as_str().unwrap()[..10] {
            read if state
                .refuse_read
                .is_some_and(|(refused, _)| refused == read) =>
            {
                let text = state.refuse_read.map(|(_, text)| text);
                Err(json!({ "code": 3, "message": text }))
            }
            "0x8da5cb5b" => Ok(word(&state.owner)),
            "0xab221a76" => Ok(word(&state.settler)),
            "0xfc0c546a" => Ok(word(&state.token)),
            "0xe3f048c9" => match state.revert {
                Some(data) => {
                    Err(json!({ "code": 3, "message": "execution reverted", "data": data }))
                }
                None => Ok(json!("0x")),
            },
            _ => {
                // The contract's word for an invoice is read in the final block only.
                assert_eq!(request["params"][1], json!({ "blockHash": FINAL }));
                Ok(word(&state.payment))
            }
        },
        other => panic!("{other}"),
    }
}

/// The receipt of a transaction that did not revert, in the block the node calls final.
pub fn receipt(tx: [u8; 32], events: &[Value]) -> Value {
    json!({
        "transactionHash": format!("0x{}", hex::encode(tx)),
        "blockNumber": "0x10",
        "status": "0x1",
        "logs": events,
    })
}

/// The event `Settled` as a receipt holds it, the amount in hexadecimal digits.
pub fn settled(
    contract: [u8; 20],
    invoice_key: [u8; 32],
    merchant: [u8; 20],
    amount: &str,
) -> Value {
    json!({
        "address": format!("0x{}", hex::encode(contract)),
        "topics": [
            "0x16cfaad9ef877ffdcfedd9eae2009b4d27454094546f8fab5fbb10129037afc8",
            word(&hex::encode(invoice_key)),
            word(&hex::encode(merchant)),
        ],
        "data": word(amount),
    })
}

/// A secret, through the only way in: a private file.
pub fn secret(text: &str) -> Secret {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), text).unwrap();
    std::fs::set_permissions(file.path(), std::fs::Permissions::from_mode(0o600)).unwrap();
    pay_core::secrets::load(file.path()).unwrap()
}

/// The testnet's parameters with the fake node's contract and token.
pub fn params() -> SettlementParams {
    let mut params = TESTNET.settlement;
    params.contract = Some(CONTRACT);
    params.token = Some(TOKEN);
    params
}
