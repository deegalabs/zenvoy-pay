//! A fake facilitator, a fake upstream and a client, all over plain sockets on 127.0.0.1, so that a
//! test sees and sends the exact bytes of each request.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use merchant_client::digest::{self, Body, Request};
use merchant_client::mac;
use serde_json::{json, Value};

/// Test values, made for these files.
pub const KEY: &str = "5a1c0ffee0ddba11fee1dead0123456789abcdef0123456789abcdef01234567";
pub const KEY_ID: &str = "shop-canary-key-id";
pub const NONCE: &str = "Nonce_canary-0123456789";
pub const TXID: &str = "7f3a9b2c4d5e6f7a8b9c0d1e2f3a4b5c6d7e8f9a0b1c2d3e4f5a6b7c8d9e0f00";
pub const HOST: &str = "shop.example";

/// One request as it arrived at a fake.
#[derive(Clone)]
pub struct Seen {
    pub line: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Seen {
    pub fn method(&self) -> &str {
        self.line.split(' ').next().unwrap()
    }

    pub fn target(&self) -> &str {
        self.line.split(' ').nth(1).unwrap()
    }

    pub fn all(&self, name: &str) -> Vec<&str> {
        let named = self
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name));
        named.map(|(_, v)| v.as_str()).collect()
    }

    pub fn header(&self, name: &str) -> &str {
        match self.all(name)[..] {
            [one] => one,
            ref other => panic!("{name}: {other:?}"),
        }
    }

    pub fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

#[derive(Clone)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    pub delay: Duration,
    /// Sent as it is, in place of all the above but the delay.
    pub raw: Option<Vec<u8>>,
}

impl Reply {
    pub fn json(value: &Value) -> Self {
        Self::of(200, value.to_string().as_bytes())
    }

    pub fn of(status: u16, body: &[u8]) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: body.to_vec(),
            delay: Duration::ZERO,
            raw: None,
        }
    }

    pub fn header(mut self, name: &str, value: &str) -> Self {
        self.headers.push((name.to_owned(), value.to_owned()));
        self
    }

    pub fn raw(answer: &[u8]) -> Self {
        let mut reply = Self::of(0, b"");
        reply.raw = Some(answer.to_vec());
        reply
    }

    pub fn after(mut self, delay: Duration) -> Self {
        self.delay = delay;
        self
    }
}

type Head = (String, Vec<(String, String)>);

fn read_head(reader: &mut impl BufRead) -> Option<Head> {
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).ok()?;
        let line = line.trim_end();
        if line.is_empty() {
            return Some((first.trim_end().to_owned(), headers));
        }
        let (name, value) = line.split_once(':')?;
        headers.push((name.to_owned(), value.trim().to_owned()));
    }
}

fn length_of(headers: &[(String, String)]) -> usize {
    let found = headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case("content-length"));
    found.map_or(0, |(_, v)| v.parse().unwrap())
}

/// Answers every request with what `answer` gives, and keeps each request.
fn serve(answer: impl Fn(&Seen) -> Reply + Send + Sync + 'static) -> (SocketAddr, Log) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let log = Log::default();
    let (kept, answer) = (log.clone(), Arc::new(answer));
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let stream = stream.unwrap();
            let (kept, answer) = (kept.clone(), answer.clone());
            std::thread::spawn(move || {
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                let mut writer = stream;
                while let Some((line, headers)) = read_head(&mut reader) {
                    let mut body = vec![0; length_of(&headers)];
                    reader.read_exact(&mut body).unwrap();
                    let seen = Seen {
                        line,
                        headers,
                        body,
                    };
                    kept.0.lock().unwrap().push(seen.clone());
                    let reply = answer(&seen);
                    std::thread::sleep(reply.delay);
                    let mut out = format!("HTTP/1.1 {} X\r\n", reply.status).into_bytes();
                    for (name, value) in &reply.headers {
                        out.extend(format!("{name}: {value}\r\n").bytes());
                    }
                    out.extend(format!("content-length: {}\r\n\r\n", reply.body.len()).bytes());
                    out.extend(&reply.body);
                    if let Some(raw) = reply.raw {
                        out = raw;
                    }
                    if writer.write_all(&out).is_err() {
                        return;
                    }
                }
            });
        }
    });
    (address, log)
}

#[derive(Clone, Default)]
pub struct Log(Arc<Mutex<Vec<Seen>>>);

impl Log {
    pub fn all(&self) -> Vec<Seen> {
        self.0.lock().unwrap().clone()
    }

    pub fn count(&self) -> usize {
        self.0.lock().unwrap().len()
    }

    /// Waits for `n` requests.
    pub fn wait(&self, n: usize) -> Vec<Seen> {
        let until = Instant::now() + Duration::from_secs(10);
        while self.count() < n {
            assert!(Instant::now() < until, "only {} requests", self.count());
            std::thread::sleep(Duration::from_millis(10));
        }
        self.all()
    }
}

pub fn option() -> Value {
    json!({
        "scheme": "exact",
        "network": "zcash:testnet",
        "asset": "ZEC",
        "amount": "100000",
        "payTo": "utest1canarypayee",
        "maxTimeoutSeconds": 300,
        "extra": { "memoBinding": { "version": 1, "nonce": NONCE } }
    })
}

pub fn invoice() -> Value {
    json!({ "challenge": option(), "closes_at_ms": 2, "server_time_ms": 1 })
}

pub fn served() -> Value {
    json!({ "result": "serve", "txid": TXID, "network": "zcash:testnet" })
}

/// That no payment is known yet, for an invoice that is still open.
pub fn not_yet() -> Value {
    let mut answer = invoice();
    answer["result"] = json!("not-yet");
    answer
}

/// What the payer of `NONCE` may see of its invoice, while it is open.
pub fn read_invoice() -> Value {
    json!({
        "result": "invoice",
        "state": "ISSUED",
        "challenge": option(),
        "closes_at_ms": 2,
        "server_time_ms": 1,
        "payout_amount": "350000000000000000",
        "payout_decimals": 18,
        "invoice_key": format!("0x{}", "ab".repeat(32)),
    })
}

pub struct Facilitator {
    pub address: SocketAddr,
    log: Log,
    bad_mac: Arc<Mutex<Vec<String>>>,
    pub invoices: Arc<Mutex<Reply>>,
    pub verify: Arc<Mutex<Reply>>,
    pub read: Arc<Mutex<Reply>>,
}

/// Whether the call is signed with `KEY` over the bytes that arrived.
fn signed(seen: &Seen) -> bool {
    let call = mac::Call {
        method: seen.method(),
        target: seen.target().as_bytes(),
        timestamp_ms: mac::timestamp(seen.header("zenvoy-timestamp")).unwrap(),
        request_id: seen.header("zenvoy-request-id"),
        body: &seen.body,
    };
    let key = mac::Key::from_hex(KEY.as_bytes()).unwrap();
    let tag = hex::decode(seen.header("zenvoy-mac")).unwrap();
    seen.header("zenvoy-key-id") == KEY_ID && mac::verify(&key, &call, &tag)
}

impl Facilitator {
    pub fn start() -> Self {
        let invoices = Arc::new(Mutex::new(Reply::json(&invoice())));
        let verify = Arc::new(Mutex::new(Reply::json(&served())));
        let read = Arc::new(Mutex::new(Reply::json(&read_invoice())));
        let bad_mac = Arc::new(Mutex::new(Vec::new()));
        let (i, v, r) = (invoices.clone(), verify.clone(), read.clone());
        let bad = bad_mac.clone();
        let (address, log) = serve(move |seen| {
            if !signed(seen) {
                bad.lock().unwrap().push(seen.line.clone());
                return Reply::of(401, b"bad mac");
            }
            match seen.target() {
                "/v1/invoices" => i.lock().unwrap().clone(),
                "/v1/verify" => v.lock().unwrap().clone(),
                "/v1/invoices/read" => r.lock().unwrap().clone(),
                _ => Reply::of(404, b""),
            }
        });
        Self {
            address,
            log,
            bad_mac,
            invoices,
            verify,
            read,
        }
    }

    /// The calls that arrived, each of them signed over its own bytes.
    pub fn calls(&self) -> Vec<Seen> {
        let bad = self.bad_mac.lock().unwrap();
        assert!(bad.is_empty(), "calls with a wrong MAC: {bad:?}");
        self.log.all()
    }

    pub fn wait(&self, n: usize) {
        self.log.wait(n);
    }
}

pub struct Upstream {
    pub address: SocketAddr,
    pub log: Log,
    pub reply: Arc<Mutex<Reply>>,
}

impl Upstream {
    pub fn start() -> Self {
        let reply = Arc::new(Mutex::new(Reply::of(200, b"the goods")));
        let kept = reply.clone();
        let (address, log) = serve(move |_| kept.lock().unwrap().clone());
        Self {
            address,
            log,
            reply,
        }
    }
}

pub const ROUTES: &str = r#"
[[route]]
method = "GET"
path = "/paid"
amount_zat = 100000
body = "bytes"

[[route]]
method = "POST"
path = "/paid"
amount_zat = 100000
body = "bytes"
max_body_bytes = 64
"#;

/// A configuration in a folder of its own, with its key file.
pub fn configured(text: &str) -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let key = dir.path().join("api.key");
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&key)
        .unwrap();
    file.write_all(format!("{KEY}\n").as_bytes()).unwrap();
    let config = dir.path().join("merchant.toml");
    let text = text.replace("KEY_FILE", key.to_str().unwrap());
    std::fs::write(&config, text).unwrap();
    // Whatever the umask of the machine: `serve` refuses a file others may write.
    std::fs::set_permissions(&config, std::fs::Permissions::from_mode(0o600)).unwrap();
    (dir, config)
}

/// The text of a configuration with `top` among its first lines and `routes` at its end.
pub fn config_text(facilitator: &str, upstream: &str, top: &str, routes: &str) -> String {
    let mut lines = vec![
        format!("facilitator = \"{facilitator}\""),
        format!("key_id = \"{KEY_ID}\""),
        format!("upstream = \"{upstream}\""),
        "key_file = \"KEY_FILE\"".to_owned(),
        "listen = \"127.0.0.1:0\"".to_owned(),
        format!("allowed_hosts = [\"{HOST}\"]"),
    ];
    lines.push(top.to_owned());
    lines.push(routes.to_owned());
    lines.join("\n")
}

pub struct Proxy {
    pub address: SocketAddr,
    pub facilitator: Facilitator,
    pub upstream: Upstream,
    child: Child,
    _dir: tempfile::TempDir,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Proxy {
    pub fn start() -> Self {
        Self::with("", ROUTES)
    }

    pub fn with(top: &str, routes: &str) -> Self {
        Self::spawn(&[], None, top, routes)
    }

    /// `serve` run by `wrapper`, if one is given, in front of `upstream` or of a fake one.
    pub fn spawn(
        wrapper: &[&str],
        upstream_at: Option<SocketAddr>,
        top: &str,
        routes: &str,
    ) -> Self {
        let (facilitator, upstream) = (Facilitator::start(), Upstream::start());
        let text = config_text(
            &format!("http://{}", facilitator.address),
            &format!("http://{}", upstream_at.unwrap_or(upstream.address)),
            top,
            routes,
        );
        let (dir, config) = configured(&text);
        let mut command: Vec<&str> = wrapper.to_vec();
        command.push(env!("CARGO_BIN_EXE_merchant"));
        let mut child = Command::new(command[0])
            .args(&command[1..])
            .args(["serve", "--config"])
            .arg(config)
            // Neither is read: a call that went to the proxy named here would fail.
            .env("http_proxy", "http://127.0.0.1:9")
            .env("HTTP_PROXY", "http://127.0.0.1:9")
            .env("ALL_PROXY", "http://127.0.0.1:9")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let mut first = String::new();
        let mut out = BufReader::new(child.stdout.take().unwrap());
        out.read_line(&mut first).unwrap();
        let Some(address) = first.trim_end().strip_prefix("listening on ") else {
            let mut err = String::new();
            child
                .stderr
                .take()
                .unwrap()
                .read_to_string(&mut err)
                .unwrap();
            panic!("serve did not start: {first}{err}");
        };
        Self {
            address: address.parse().unwrap(),
            facilitator,
            upstream,
            child,
            _dir: dir,
        }
    }

    /// Stops the proxy and gives everything it logged.
    pub fn stop(mut self) -> String {
        std::thread::sleep(Duration::from_millis(200));
        self.child.kill().unwrap();
        let mut err = String::new();
        let mut pipe = self.child.stderr.take().unwrap();
        pipe.read_to_string(&mut err).unwrap();
        err
    }

    pub fn send(&self, raw: &[u8]) -> Response {
        send(self.address, raw)
    }

    /// A request to `HOST` with these header lines and body.
    pub fn request(&self, method: &str, target: &str, headers: &[&str], body: &[u8]) -> Response {
        self.send(&raw(method, target, headers, body))
    }

    pub fn get(&self, target: &str, headers: &[&str]) -> Response {
        self.request("GET", target, headers, b"")
    }

    /// A request that carries a proof.
    pub fn pay(&self, method: &str, target: &str, body: &[u8]) -> Response {
        self.request(method, target, &[&proof()], body)
    }
}

pub fn raw(method: &str, target: &str, headers: &[&str], body: &[u8]) -> Vec<u8> {
    let mut out = format!("{method} {target} HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n");
    for header in headers {
        out.push_str(header);
        out.push_str("\r\n");
    }
    if !body.is_empty() {
        out.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    out.push_str("\r\n");
    let mut out = out.into_bytes();
    out.extend_from_slice(body);
    out
}

/// The header line of a proof for `NONCE`, naming `TXID`.
pub fn proof() -> String {
    let value = json!({
        "x402Version": 2,
        "accepted": option(),
        "payload": { "txid": TXID },
    });
    proof_of(value.to_string().as_bytes())
}

pub fn proof_of(json: &[u8]) -> String {
    format!("PAYMENT-SIGNATURE: {}", STANDARD.encode(json))
}

pub struct Response {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    pub fn all(&self, name: &str) -> Vec<&str> {
        let named = self
            .headers
            .iter()
            .filter(|(n, _)| n.eq_ignore_ascii_case(name));
        named.map(|(_, v)| v.as_str()).collect()
    }

    pub fn header(&self, name: &str) -> &str {
        match self.all(name)[..] {
            [one] => one,
            ref other => panic!("{} {name}: {other:?}", self.status),
        }
    }

    /// The JSON a base64 header holds.
    pub fn decoded(&self, name: &str) -> Value {
        serde_json::from_slice(&STANDARD.decode(self.header(name)).unwrap()).unwrap()
    }
}

/// Sends the bytes and reads until the server closes.
pub fn send(address: SocketAddr, raw: &[u8]) -> Response {
    let mut stream = TcpStream::connect(address).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream.write_all(raw).unwrap();
    let mut all = Vec::new();
    // A server that refuses early may reset the connection after its answer.
    let _ = stream.read_to_end(&mut all);
    let mut reader = BufReader::new(all.as_slice());
    let (line, headers) = loop {
        let Some((line, headers)) = read_head(&mut reader) else {
            panic!("no answer");
        };
        // `100 Continue` comes before the answer to a request that asked for it.
        if !line.starts_with("HTTP/1.1 100 ") {
            break (line, headers);
        }
    };
    let mut body = Vec::new();
    reader.read_to_end(&mut body).unwrap();
    Response {
        status: line.split(' ').nth(1).unwrap().parse().unwrap(),
        headers,
        body,
    }
}

/// The digest of a request to `HOST`, in hex, as `merchant-client` builds it.
pub fn digest_of(method: &str, target: &str, body: &[u8]) -> String {
    let request = Request {
        method,
        host: HOST,
        target: target.as_bytes(),
        body: Body::Bytes(body),
    };
    hex::encode(digest::of(&request).unwrap())
}
