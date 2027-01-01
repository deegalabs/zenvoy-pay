//! A narrow Ethereum JSON-RPC client: the calls a payout needs and no others.
//!
//! The endpoint is believed about the chain's state, but not about anything this side can check:
//! answers have a size limit and exact shapes, and no text from the node is kept.

use std::fmt;
use std::time::Duration;

use pay_core::settlement::{PayoutTxId, Receipt};
use reqwest::Url;
use serde_json::{json, Value};

use crate::types::Address;

/// Larger than any answer the service asks for. The receipt of a stranger's transaction can be larger, and
/// is refused.
const MAX_ANSWER_BYTES: usize = 256 * 1024;
pub(crate) const RECEIPT: &str = "eth_getTransactionReceipt";
const REVERTED: &str = "execution reverted";
/// Refusals an operator can act on, as geth and its forks word them. Only these texts are shown: a
/// provider may repeat the URL, with its access key, in its own.
const KNOWN_REFUSALS: &[&str] = &[
    "insufficient funds",
    "nonce too low",
    "already known",
    "underpriced",
    REVERTED,
    "limit exceeded",
];

/// Why a call failed. No variant carries the URL, which may hold an access key.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RpcError {
    #[error("the RPC URL must be https, or http to a loopback IP address, without a user name")]
    Url,
    #[error("the TLS provider: {0}")]
    Tls(#[from] pay_core::tls::TlsProviderError),
    #[error("the HTTP client could not be built")]
    Client,
    #[error("the node did not answer in time")]
    Timeout,
    #[error("no connection to the node")]
    Connect,
    #[error("the connection to the node failed during the request")]
    Transport,
    #[error("the node answered with HTTP status {0}")]
    Status(u16),
    #[error("the node's answer is larger than {MAX_ANSWER_BYTES} bytes")]
    TooLarge,
    #[error("the node's answer to {0} is not what the method returns")]
    Malformed(&'static str),
    #[error("the node refused {method}: {code} {reason}{}", error_data(.reason, .selector))]
    Node {
        method: &'static str,
        code: i64,
        /// One of [`KNOWN_REFUSALS`], or a fixed text for any other.
        reason: &'static str,
        /// The first four bytes of what a reverted call returned, which name the error.
        selector: Option<[u8; 4]>,
    },
}

impl RpcError {
    /// Whether the contract that was called reverted.
    pub(crate) fn is_revert(&self) -> bool {
        matches!(self, Self::Node { reason, .. } if *reason == REVERTED)
    }
}

/// The selector as text, so that an error without a name here can be looked up. Only of a revert: the
/// data of any other refusal is the provider's own.
fn error_data(reason: &str, selector: &Option<[u8; 4]>) -> String {
    match selector {
        Some(selector) if reason == REVERTED => format!(" (error {})", to_hex(selector)),
        _ => String::new(),
    }
}

pub struct RpcClient {
    http: reqwest::Client,
    url: Url,
}

/// Without the URL, for the reason given at [`RpcError`].
impl fmt::Debug for RpcClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("RpcClient")
    }
}

impl RpcClient {
    /// `deadline` covers one whole request, from connecting to the last byte of the answer.
    pub fn new(url: &str, deadline: Duration) -> Result<Self, RpcError> {
        Self::build(reqwest::Client::builder(), url, deadline)
    }

    fn build(
        http: reqwest::ClientBuilder,
        url: &str,
        deadline: Duration,
    ) -> Result<Self, RpcError> {
        // reqwest panics when it builds a client in a process without a TLS provider.
        pay_core::tls::check_installed()?;
        let url = Url::parse(url).map_err(|_| RpcError::Url)?;
        let user = !url.username().is_empty() || url.password().is_some();
        let host = url.host_str().unwrap_or_default();
        let private = pay_core::endpoint::https_or_loopback_http(url.scheme(), host);
        if user || !private {
            return Err(RpcError::Url);
        }
        let http = http
            .timeout(deadline)
            // A redirect could lead to a plain-text or an internal address.
            .redirect(reqwest::redirect::Policy::none())
            // The default reads the proxy from the environment.
            .no_proxy()
            .build()
            .map_err(|_| RpcError::Client)?;
        Ok(Self { http, url })
    }

    /// `eth_chainId`
    pub async fn chain_id(&self) -> Result<u64, RpcError> {
        self.quantity("eth_chainId", json!([])).await
    }

    /// `eth_getTransactionCount`, transactions still waiting in the node's pool included.
    pub async fn next_nonce(&self, account: Address) -> Result<u64, RpcError> {
        let params = json!([account.to_string(), "pending"]);
        self.quantity("eth_getTransactionCount", params).await
    }

    /// `eth_getTransactionCount` in the latest block: every account nonce below it is used.
    pub async fn latest_nonce(&self, account: Address) -> Result<u64, RpcError> {
        let params = json!([account.to_string(), "latest"]);
        self.quantity("eth_getTransactionCount", params).await
    }

    /// The newest block the node calls final: `eth_getBlockByNumber` with the tag `finalized`. No block
    /// is an error. Public BSC nodes name it and refuse to read state at the tag itself, so state is
    /// read at the hash.
    pub async fn final_block(&self) -> Result<FinalBlock, RpcError> {
        const METHOD: &str = "eth_getBlockByNumber";
        let block = self.request(METHOD, json!(["finalized", false])).await?;
        let named = quantity(&block["number"]).zip(hash(&block["hash"]));
        let (height, hash) = named.ok_or(RpcError::Malformed(METHOD))?;
        Ok(FinalBlock { height, hash })
    }

    /// `eth_getTransactionCount` at `block`: every account nonce below it is used there. A node that
    /// does not have the block answers with an error.
    pub async fn nonce_at(&self, account: Address, block: &FinalBlock) -> Result<u64, RpcError> {
        let params = json!([account.to_string(), block.id()]);
        self.quantity("eth_getTransactionCount", params).await
    }

    /// `eth_gasPrice`, in wei.
    pub async fn gas_price(&self) -> Result<u64, RpcError> {
        self.quantity("eth_gasPrice", json!([])).await
    }

    /// `eth_call` of a view function, on the latest block.
    pub async fn read(&self, contract: Address, data: &[u8]) -> Result<Vec<u8>, RpcError> {
        self.call(view(contract, data), json!("latest")).await
    }

    /// [`Self::read`] at `block`.
    pub async fn read_at(
        &self,
        contract: Address,
        data: &[u8],
        block: &FinalBlock,
    ) -> Result<Vec<u8>, RpcError> {
        self.call(view(contract, data), block.id()).await
    }

    /// `eth_call` of a transaction before it is signed: an error when it would revert or run out of
    /// `gas`. It is a forecast; the state can change before the transaction is included.
    pub async fn try_out(
        &self,
        from: Address,
        contract: Address,
        gas: u64,
        data: &[u8],
    ) -> Result<(), RpcError> {
        let call = json!({
            "from": from.to_string(),
            "to": contract.to_string(),
            "gas": format!("{gas:#x}"),
            "data": to_hex(data),
        });
        self.call(call, json!("latest")).await.map(drop)
    }

    async fn call(&self, call: Value, block: Value) -> Result<Vec<u8>, RpcError> {
        const METHOD: &str = "eth_call";
        let result = self.request(METHOD, json!([call, block])).await?;
        bytes(&result).ok_or(RpcError::Malformed(METHOD))
    }

    /// `eth_sendRawTransaction`. The node returns the transaction's hash.
    pub async fn send_raw(&self, raw: &[u8]) -> Result<PayoutTxId, RpcError> {
        const METHOD: &str = "eth_sendRawTransaction";
        let result = self.request(METHOD, json!([to_hex(raw)])).await?;
        hash(&result).ok_or(RpcError::Malformed(METHOD))
    }

    /// `eth_getTransactionReceipt`. `None` while the transaction is in no block.
    pub async fn receipt(&self, tx: PayoutTxId) -> Result<Option<Receipt>, RpcError> {
        let answer = self.whole_receipt(tx).await?;
        Ok(answer.map(|(receipt, _)| receipt))
    }

    /// [`Self::receipt`] with every event of the transaction, in its order.
    pub async fn receipt_and_logs(
        &self,
        tx: PayoutTxId,
    ) -> Result<Option<(Receipt, Vec<Log>)>, RpcError> {
        let Some((receipt, answer)) = self.whole_receipt(tx).await? else {
            return Ok(None);
        };
        let logs = answer["logs"].as_array();
        let logs = logs.and_then(|logs| logs.iter().map(read_log).collect());
        Ok(Some((receipt, logs.ok_or(RpcError::Malformed(RECEIPT))?)))
    }

    /// The receipt, and the answer it was read from.
    async fn whole_receipt(&self, tx: PayoutTxId) -> Result<Option<(Receipt, Value)>, RpcError> {
        let result = self.request(RECEIPT, json!([to_hex(&tx)])).await?;
        if result.is_null() {
            return Ok(None);
        }
        match read_receipt(&result) {
            Some(receipt) if receipt.tx == tx => Ok(Some((receipt, result))),
            _ => Err(RpcError::Malformed(RECEIPT)),
        }
    }

    async fn quantity(&self, method: &'static str, params: Value) -> Result<u64, RpcError> {
        let result = self.request(method, params).await?;
        quantity(&result).ok_or(RpcError::Malformed(method))
    }

    /// One request per HTTP exchange, so a fixed id is enough.
    async fn request(&self, method: &'static str, params: Value) -> Result<Value, RpcError> {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        let mut response = self
            .http
            .post(self.url.clone())
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| http_error(&e))?;
        if !response.status().is_success() {
            return Err(RpcError::Status(response.status().as_u16()));
        }
        let mut answer = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(|e| http_error(&e))? {
            if answer.len() + chunk.len() > MAX_ANSWER_BYTES {
                return Err(RpcError::TooLarge);
            }
            answer.extend_from_slice(&chunk);
        }
        let mut answer: Value =
            serde_json::from_slice(&answer).map_err(|_| RpcError::Malformed(method))?;
        if let Some(error) = answer.get("error").filter(|e| !e.is_null()) {
            return Err(node_error(method, error));
        }
        match answer.get_mut("result") {
            Some(result) => Ok(result.take()),
            None => Err(RpcError::Malformed(method)),
        }
    }
}

/// An event as a receipt holds it, of any contract.
pub struct Log {
    pub contract: [u8; 20],
    pub topics: Vec<[u8; 32]>,
    pub data: Vec<u8>,
}

/// A block that the node calls final.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FinalBlock {
    pub height: u64,
    pub hash: [u8; 32],
}

impl FinalBlock {
    /// The block parameter that names it by its hash (EIP-1898).
    fn id(&self) -> Value {
        json!({ "blockHash": to_hex(&self.hash) })
    }
}

/// The call of a view function.
fn view(contract: Address, data: &[u8]) -> Value {
    json!({ "to": contract.to_string(), "data": to_hex(data) })
}

fn http_error(error: &reqwest::Error) -> RpcError {
    if error.is_timeout() {
        RpcError::Timeout
    } else if error.is_connect() {
        RpcError::Connect
    } else {
        RpcError::Transport
    }
}

fn node_error(method: &'static str, error: &Value) -> RpcError {
    let message = error["message"].as_str().unwrap_or_default();
    let known = KNOWN_REFUSALS
        .iter()
        .find(|known| message.contains(**known));
    RpcError::Node {
        method,
        code: error["code"].as_i64().unwrap_or_default(),
        reason: known.copied().unwrap_or("(reason not shown)"),
        selector: bytes(&error["data"]).and_then(|data| data.first_chunk().copied()),
    }
}

fn read_receipt(value: &Value) -> Option<Receipt> {
    Some(Receipt {
        tx: hash(&value["transactionHash"])?,
        height: quantity(&value["blockNumber"])?,
        succeeded: match quantity(&value["status"])? {
            0 => false,
            1 => true,
            _ => return None,
        },
    })
}

fn read_log(value: &Value) -> Option<Log> {
    let topics = value["topics"].as_array()?;
    Some(Log {
        contract: bytes(&value["address"])?.try_into().ok()?,
        topics: topics.iter().map(hash).collect::<Option<_>>()?,
        data: bytes(&value["data"])?,
    })
}

fn to_hex(bytes: &[u8]) -> String {
    format!("0x{}", hex::encode(bytes))
}

fn quantity(value: &Value) -> Option<u64> {
    let digits = value.as_str()?.strip_prefix("0x")?;
    // `from_str_radix` alone also accepts a leading plus sign.
    if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(digits, 16).ok()
}

fn bytes(value: &Value) -> Option<Vec<u8>> {
    hex::decode(value.as_str()?.strip_prefix("0x")?).ok()
}

fn hash(value: &Value) -> Option<[u8; 32]> {
    bytes(value)?.try_into().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;

    const DEADLINE: Duration = Duration::from_secs(5);

    /// Reads one HTTP request and returns its body.
    fn read_body(stream: &mut impl Read) -> String {
        let mut seen = Vec::new();
        let mut byte = [0];
        while !seen.ends_with(b"\r\n\r\n") {
            stream.read_exact(&mut byte).unwrap();
            seen.push(byte[0]);
        }
        let head = String::from_utf8(seen).unwrap().to_lowercase();
        let length = head.split("content-length: ").nth(1).unwrap();
        let length = length.split("\r\n").next().unwrap().parse().unwrap();
        let mut body = vec![0; length];
        stream.read_exact(&mut body).unwrap();
        String::from_utf8(body).unwrap()
    }

    fn http(status: &str, body: &str) -> String {
        let length = body.len();
        format!("HTTP/1.1 {status}\r\ncontent-length: {length}\r\nconnection: close\r\n\r\n{body}")
    }

    /// A node for one request: `serve` gets the open connection. Returns the URL and the thread.
    fn node<T: Send + 'static>(
        serve: impl FnOnce(TcpStream) -> T + Send + 'static,
    ) -> (String, std::thread::JoinHandle<T>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let thread = std::thread::spawn(move || serve(listener.accept().unwrap().0));
        (address.to_string(), thread)
    }

    fn client(address: &str, deadline: Duration) -> RpcClient {
        let _ = pay_core::tls::install_tls_provider();
        RpcClient::new(&format!("http://{address}/key-in-path"), deadline).unwrap()
    }

    /// A client whose one request gets `answer`, and the thread that returns the request.
    fn answering(answer: String) -> (RpcClient, std::thread::JoinHandle<Value>) {
        let (address, thread) = node(move |mut stream| {
            let body = read_body(&mut stream);
            // The client may hang up early on an answer that is too large.
            let _ = stream.write_all(answer.as_bytes());
            serde_json::from_str(&body).unwrap()
        });
        (client(&address, DEADLINE), thread)
    }

    fn result(result: Value) -> (RpcClient, std::thread::JoinHandle<Value>) {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "result": result });
        answering(http("200 OK", &body.to_string()))
    }

    fn address(byte: u8) -> Address {
        Address::from_bytes([byte; 20]).unwrap()
    }

    #[tokio::test]
    async fn each_call_sends_its_method_and_reads_its_answer() {
        let (a, b) = (address(0x11), address(0x22));

        let (rpc, sent) = result(json!("0x61"));
        assert_eq!(rpc.chain_id().await, Ok(0x61));
        let sent = sent.join().unwrap();
        assert_eq!(sent["method"], "eth_chainId");
        assert_eq!(sent["jsonrpc"], "2.0");

        let (rpc, sent) = result(json!("0x0"));
        assert_eq!(rpc.next_nonce(a).await, Ok(0));
        let sent = sent.join().unwrap();
        assert_eq!(sent["method"], "eth_getTransactionCount");
        assert_eq!(sent["params"], json!([a.to_string(), "pending"]));

        let (rpc, sent) = result(json!("0x3b9aca00"));
        assert_eq!(rpc.gas_price().await, Ok(1_000_000_000));
        assert_eq!(sent.join().unwrap()["method"], "eth_gasPrice");

        let (rpc, sent) = result(json!("0x0102"));
        assert_eq!(rpc.read(b, &[0xab]).await, Ok(vec![1, 2]));
        let sent = sent.join().unwrap();
        assert_eq!(sent["method"], "eth_call");
        let call = json!({ "to": b.to_string(), "data": "0xab" });
        assert_eq!(sent["params"], json!([call, "latest"]));

        let block = FinalBlock {
            height: 0x10,
            hash: [0x44; 32],
        };
        let at = json!({ "blockHash": to_hex(&[0x44; 32]) });
        let (rpc, sent) = result(json!({ "number": "0x10", "hash": to_hex(&[0x44; 32]) }));
        assert_eq!(rpc.final_block().await, Ok(block));
        let sent = sent.join().unwrap();
        assert_eq!(sent["method"], "eth_getBlockByNumber");
        assert_eq!(sent["params"], json!(["finalized", false]));

        let (rpc, sent) = result(json!("0x7"));
        assert_eq!(rpc.nonce_at(a, &block).await, Ok(7));
        let sent = sent.join().unwrap();
        assert_eq!(sent["method"], "eth_getTransactionCount");
        assert_eq!(sent["params"], json!([a.to_string(), at]));

        let (rpc, sent) = result(json!("0x0102"));
        assert_eq!(rpc.read_at(b, &[0xab], &block).await, Ok(vec![1, 2]));
        assert_eq!(sent.join().unwrap()["params"], json!([call, at]));

        let (rpc, sent) = result(json!("0x"));
        assert_eq!(rpc.try_out(a, b, 200, &[0xab]).await, Ok(()));
        let call = json!({
            "from": a.to_string(), "to": b.to_string(), "gas": "0xc8", "data": "0xab"
        });
        assert_eq!(sent.join().unwrap()["params"], json!([call, "latest"]));

        let tx = [0x33; 32];
        let (rpc, sent) = result(json!(to_hex(&tx)));
        assert_eq!(rpc.send_raw(&[0xf8, 0x01]).await, Ok(tx));
        let sent = sent.join().unwrap();
        assert_eq!(sent["method"], "eth_sendRawTransaction");
        assert_eq!(sent["params"], json!(["0xf801"]));
    }

    #[tokio::test]
    async fn a_node_that_names_no_final_block_gives_no_answer() {
        let hash = to_hex(&[0x44; 32]);
        for named in [
            Value::Null,
            json!({ "number": "0x10" }),
            json!({ "hash": hash }),
            json!({ "number": null, "hash": hash }),
        ] {
            let (rpc, _) = result(named);
            let refused = Err(RpcError::Malformed("eth_getBlockByNumber"));
            assert_eq!(rpc.final_block().await, refused);
        }
    }

    #[tokio::test]
    async fn a_receipt_is_read_only_for_the_transaction_asked() {
        let tx = [0x33; 32];
        let receipt = |hash: [u8; 32], status: &str| json!({ "transactionHash": to_hex(&hash), "blockNumber": "0x10", "status": status });
        for (status, succeeded) in [("0x1", true), ("0x0", false)] {
            let (rpc, sent) = result(receipt(tx, status));
            let height = 16;
            let expected = Receipt {
                tx,
                height,
                succeeded,
            };
            assert_eq!(rpc.receipt(tx).await, Ok(Some(expected)));
            let sent = sent.join().unwrap();
            assert_eq!(sent["method"], "eth_getTransactionReceipt");
            assert_eq!(sent["params"], json!([to_hex(&tx)]));
        }
        let (rpc, _) = result(Value::Null);
        assert_eq!(rpc.receipt(tx).await, Ok(None));
        for wrong in [receipt([0x44; 32], "0x1"), receipt(tx, "0x2"), json!({})] {
            let (rpc, _) = result(wrong);
            let refused = Err(RpcError::Malformed("eth_getTransactionReceipt"));
            assert_eq!(rpc.receipt(tx).await, refused);
        }
    }

    #[tokio::test]
    async fn an_answer_that_is_no_quantity_is_refused() {
        let too_big = "0x10000000000000000";
        for wrong in [
            json!("97"),
            json!(97),
            json!("0x"),
            json!("0x+61"),
            json!(too_big),
        ] {
            let (rpc, _) = result(wrong.clone());
            let refused = Err(RpcError::Malformed("eth_chainId"));
            assert_eq!(rpc.chain_id().await, refused, "{wrong}");
        }
        for wrong in ["", "[]", "{}", "not json"] {
            let (rpc, _) = answering(http("200 OK", wrong));
            let refused = Err(RpcError::Malformed("eth_chainId"));
            assert_eq!(rpc.chain_id().await, refused, "{wrong}");
        }
    }

    #[tokio::test]
    async fn an_error_of_the_node_is_typed_and_its_text_is_not_kept() {
        for (text, shown, data) in [
            (
                "execution reverted: /key-in-path",
                "execution reverted",
                " (error 0x01020304)",
            ),
            ("limit exceeded", "limit exceeded", ""),
            ("no such key: /key-in-path", "(reason not shown)", ""),
        ] {
            let error = json!({ "code": 3, "message": text, "data": "0x0102030405" });
            // A result next to the error does not count.
            let body = json!({ "jsonrpc": "2.0", "id": 1, "error": error, "result": "0x" });
            let (rpc, _) = answering(http("200 OK", &body.to_string()));
            let refused = RpcError::Node {
                method: "eth_call",
                code: 3,
                reason: shown,
                selector: Some([1, 2, 3, 4]),
            };
            let text = format!("the node refused eth_call: 3 {shown}{data}");
            assert_eq!(refused.to_string(), text);
            assert_eq!(rpc.read(address(1), &[]).await, Err(refused));
        }
    }

    #[tokio::test]
    async fn a_status_a_redirect_and_a_large_answer_are_refused() {
        let (rpc, _) = answering(http("429 Too Many Requests", "{}"));
        assert_eq!(rpc.chain_id().await, Err(RpcError::Status(429)));

        let moved =
            "HTTP/1.1 307 Moved\r\nlocation: http://127.0.0.1:1/\r\ncontent-length: 0\r\n\r\n";
        let (rpc, _) = answering(moved.to_owned());
        assert_eq!(rpc.chain_id().await, Err(RpcError::Status(307)));

        let (rpc, _) = answering(http("200 OK", &" ".repeat(256 * 1024 + 1)));
        assert_eq!(rpc.chain_id().await, Err(RpcError::TooLarge));
    }

    // Two threads: the client closes its socket on one while the other waits for the node.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_node_that_stops_answering_is_a_timeout_and_no_hang() {
        let deadline = Duration::from_millis(300);
        let partial = "HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n{";
        for sent in ["", partial] {
            let (address, thread) = node(move |mut stream| {
                read_body(&mut stream);
                stream.write_all(sent.as_bytes()).unwrap();
                // Holds the connection open until the client gives up.
                let _ = stream.read(&mut [0]);
            });
            let rpc = client(&address, deadline);
            let answer = tokio::time::timeout(DEADLINE, rpc.chain_id()).await;
            assert_eq!(answer, Ok(Err(RpcError::Timeout)), "{sent:?}");
            thread.join().unwrap();
        }
    }

    #[tokio::test]
    async fn a_closed_port_is_a_connection_error() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        let answer = client(&address, DEADLINE).chain_id().await;
        assert_eq!(answer, Err(RpcError::Connect));
    }

    #[test]
    fn only_https_or_http_to_a_loopback_address_is_taken() {
        let _ = pay_core::tls::install_tls_provider();
        for good in [
            "https://node.example/key",
            "http://127.0.0.1:8545",
            "http://[::1]:8545",
        ] {
            assert!(RpcClient::new(good, DEADLINE).is_ok(), "{good}");
        }
        for bad in [
            "http://node.example",
            "http://localhost:8545",
            "http://10.0.0.1:8545",
            "http://127.0.0.1.node.example",
            "https://user@node.example",
            "https://:secret@node.example",
            "ftp://127.0.0.1",
            "node.example",
            "",
        ] {
            let refused = RpcClient::new(bad, DEADLINE).unwrap_err();
            assert_eq!(refused, RpcError::Url, "{bad}");
        }
    }

    #[tokio::test]
    async fn neither_the_client_nor_its_errors_show_the_url() {
        let (rpc, _) = answering(http("500 No", ""));
        let error = rpc.chain_id().await.unwrap_err();
        let shown = format!("{rpc:?} {error:?} {error}");
        assert!(
            !shown.contains("key-in-path") && !shown.contains("127.0.0.1"),
            "{shown}"
        );
    }

    /// The tripwire of `pay-core`, on the wire: this client takes the process provider, so a peer
    /// that knows the hybrid group gets it.
    #[tokio::test]
    async fn the_client_negotiates_the_hybrid_group_and_checks_the_certificate() {
        let _ = pay_core::tls::install_tls_provider();
        let key = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
        let pkcs8 = rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der());
        let provider = rustls::crypto::CryptoProvider::get_default()
            .unwrap()
            .clone();
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![key.cert.der().clone()], pkcs8.into())
            .unwrap();
        let config = Arc::new(config);
        let root = reqwest::Certificate::from_der(key.cert.der()).unwrap();
        let trusting = reqwest::Client::builder().add_root_certificate(root);
        for (http_client, trusted) in [(trusting, true), (reqwest::Client::builder(), false)] {
            let config = config.clone();
            let (address, thread) = node(move |mut stream| {
                let mut tls = rustls::ServerConnection::new(config).unwrap();
                if tls.complete_io(&mut stream).is_err() {
                    return None;
                }
                let group = tls.negotiated_key_exchange_group().map(|g| g.name());
                let mut stream = rustls::Stream::new(&mut tls, &mut stream);
                if trusted {
                    read_body(&mut stream);
                    let answer = http("200 OK", r#"{"jsonrpc":"2.0","id":1,"result":"0x61"}"#);
                    stream.write_all(answer.as_bytes()).unwrap();
                }
                group
            });
            let url = format!("https://{address}");
            let rpc = RpcClient::build(http_client, &url, DEADLINE).unwrap();
            let answer = rpc.chain_id().await;
            let group = thread.join().unwrap();
            if trusted {
                assert_eq!(answer, Ok(0x61));
                assert_eq!(group, Some(rustls::NamedGroup::X25519MLKEM768));
            } else {
                assert_eq!(answer, Err(RpcError::Connect));
            }
        }
    }
}
