//! The one client of a lightwalletd server.
//!
//! The channel takes the TLS provider of the process (`pay_core::tls`) and the web's certificate
//! authorities. Every question ends at the deadline of the client, in one place (`within`).
//!
//! It does not bring a wallet to the tip: the blocks of a sync are answers of the server too, and
//! the step that will take them, which is not written yet, has to check each one before the wallet
//! sees it.

use std::future::Future;
use std::time::Duration;

use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use tonic::Code;
use zcash_client_backend::data_api::AccountBirthday;
use zcash_client_backend::proto::service::{
    compact_tx_streamer_client::CompactTxStreamerClient, BlockId, ChainSpec, GetMempoolTxRequest,
    TreeState, TxFilter,
};

use crate::source::{found, tip_height, ChainSource, Found, SourceError, TXID_BYTES};

/// The name a server gives the test network in a state of the chain.
const TEST_NETWORK_NAME: &str = "test";

/// The most transactions read from one mempool answer. A server that sends more is not followed
/// further: the deadline would end the call anyway, and the list is held in memory.
const MAX_MEMPOOL: usize = 100_000;

/// A lightwalletd server, asked over TLS.
#[derive(Clone)]
pub struct Lightwalletd {
    client: CompactTxStreamerClient<Channel>,
    deadline: Duration,
}

impl std::fmt::Debug for Lightwalletd {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Not the address: it may carry a key of the operator's account at the server.
        f.debug_struct("Lightwalletd")
            .field("deadline", &self.deadline)
            .finish_non_exhaustive()
    }
}

impl Lightwalletd {
    /// A client of the server at `url`, an `https` address. `deadline` covers one request, from
    /// connecting to its answer. Nothing is sent before the first question. Call it inside the
    /// runtime that will ask the questions.
    pub fn new(url: &str, deadline: Duration) -> Result<Self, SourceError> {
        Self::build(url, deadline, Self::trust())
    }

    /// Whom the client trusts: the certificate authorities compiled into this program.
    fn trust() -> ClientTlsConfig {
        ClientTlsConfig::new().with_webpki_roots()
    }

    fn build(url: &str, deadline: Duration, tls: ClientTlsConfig) -> Result<Self, SourceError> {
        // The TLS library panics when it builds a client in a process without a provider.
        pay_core::tls::check_installed()?;
        let host = url.strip_prefix("https://").unwrap_or_default();
        if host.is_empty() || host.contains(['@', ' ', '?', '#']) {
            return Err(SourceError::Url);
        }
        let endpoint = Endpoint::from_shared(url.to_owned())
            .map_err(|_| SourceError::Url)?
            .tls_config(tls)
            .map_err(|_| SourceError::Url)?;
        // A port that is written is a port number: the library takes any other as no port.
        let named = endpoint.uri().authority().ok_or(SourceError::Url)?;
        if named.as_str() != named.host() && named.port_u16().is_none() {
            return Err(SourceError::Url);
        }
        Ok(Self {
            client: CompactTxStreamerClient::new(endpoint.connect_lazy()),
            deadline,
        })
    }

    /// One question, ended at the deadline whatever the server does, from connecting to the last
    /// byte of the answer. The channel has no deadline of its own: two clocks for one question
    /// would name the same silence in two ways.
    async fn within<T>(
        &self,
        question: impl Future<Output = Result<T, SourceError>>,
    ) -> Result<T, SourceError> {
        match tokio::time::timeout(self.deadline, question).await {
            Ok(answer) => answer,
            Err(_) => Err(SourceError::Deadline),
        }
    }

    async fn ask_tip(&self) -> Result<u32, SourceError> {
        let mut client = self.client.clone();
        let block = client
            .get_latest_block(ChainSpec::default())
            .await
            .map_err(refused)?;
        tip_height(block.into_inner().height)
    }

    /// Where an account starts to be scanned: the state of the chain at the end of the block
    /// before `height`, as the server gives it.
    pub async fn birthday(&self, height: u32) -> Result<AccountBirthday, SourceError> {
        self.within(async {
            let Some(before) = height.checked_sub(1) else {
                return Err(SourceError::Answer("birthday height"));
            };
            let mut client = self.client.clone();
            let state = client
                .get_tree_state(BlockId {
                    height: u64::from(before),
                    hash: Vec::new(),
                })
                .await
                .map_err(refused)?;
            birthday_at(state.into_inner(), before)
        })
        .await
    }
}

impl ChainSource for Lightwalletd {
    async fn tip(&self) -> Result<u32, SourceError> {
        self.within(self.ask_tip()).await
    }

    async fn transaction(&self, txid: &[u8; TXID_BYTES]) -> Result<Option<Found>, SourceError> {
        self.within(async {
            let mut client = self.client.clone();
            let asked = client
                .get_transaction(TxFilter {
                    block: None,
                    index: 0,
                    hash: txid.to_vec(),
                })
                .await;
            let raw = match asked {
                Ok(raw) => raw.into_inner(),
                Err(status) if status.code() == Code::NotFound => return Ok(None),
                Err(status) => return Err(refused(status)),
            };
            // The tip is asked after the transaction, so a block mined in between is not above it.
            let tip = self.ask_tip().await?;
            found(raw.data, raw.height, tip).map(Some)
        })
        .await
    }

    async fn mempool(&self) -> Result<Vec<[u8; TXID_BYTES]>, SourceError> {
        self.within(async {
            let mut client = self.client.clone();
            let mut stream = client
                .get_mempool_tx(GetMempoolTxRequest::default())
                .await
                .map_err(refused)?
                .into_inner();
            let mut ids = Vec::new();
            while let Some(transaction) = stream.message().await.map_err(refused)? {
                ids.push(mempool_id(&transaction.txid, ids.len())?);
            }
            Ok(ids)
        })
        .await
    }
}

/// The id of one more transaction of a mempool answer that already has `held` of them.
fn mempool_id(txid: &[u8], held: usize) -> Result<[u8; TXID_BYTES], SourceError> {
    if held >= MAX_MEMPOOL {
        return Err(SourceError::Answer("mempool size"));
    }
    <[u8; TXID_BYTES]>::try_from(txid).map_err(|_| SourceError::Answer("transaction id"))
}

/// The birthday a state of the chain gives, when it is the state that was asked: of the test
/// network, at the end of the block `asked`. A state of another height would start the scan of an
/// account somewhere else than its owner chose.
///
/// Each tree is read before the library takes the state, which expects the trees of a chain: one
/// with a right leaf or a parent has its left leaf. What the trees and the hash hold is the word of
/// this server; nothing here compares it with anything.
fn birthday_at(state: TreeState, asked: u32) -> Result<AccountBirthday, SourceError> {
    if state.network != TEST_NETWORK_NAME || state.height != u64::from(asked) {
        return Err(SourceError::Answer("tree state"));
    }
    let whole = state.sapling_tree().is_ok_and(|tree| {
        tree.left().is_some() || (tree.right().is_none() && tree.parents().is_empty())
    }) && state.orchard_tree().is_ok_and(|tree| {
        tree.left().is_some() || (tree.right().is_none() && tree.parents().is_empty())
    }) && state.ironwood_tree().is_ok_and(|tree| {
        tree.left().is_some() || (tree.right().is_none() && tree.parents().is_empty())
    });
    if !whole {
        return Err(SourceError::Answer("tree state"));
    }
    AccountBirthday::from_treestate(state, None).map_err(|_| SourceError::Answer("tree state"))
}

/// A refusal of the server or of the way to it. Its text is dropped: it can name the server.
fn refused(status: tonic::Status) -> SourceError {
    match status.code() {
        Code::DeadlineExceeded => SourceError::Deadline,
        _ => SourceError::Unavailable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::Arc;
    use std::time::Instant;

    const DEADLINE: Duration = Duration::from_millis(300);
    /// Far above the deadline, far below a wait nobody ends.
    const SOON: Duration = Duration::from_secs(10);

    fn installed() {
        let _ = pay_core::tls::install_tls_provider();
    }

    #[tokio::test]
    async fn only_an_https_address_without_credentials_is_taken() {
        installed();
        for bad in [
            "http://lightwalletd.example:443",
            "http://127.0.0.1:9067",
            "grpc://lightwalletd.example",
            "https://user@lightwalletd.example",
            "https://:secret@lightwalletd.example",
            "https://lightwalletd.example/?key=1",
            "https://lightwalletd.example/#part",
            "https://lightwalletd example",
            "https://",
            "lightwalletd.example:443",
            "",
        ] {
            let refused = Lightwalletd::new(bad, DEADLINE).unwrap_err();
            assert_eq!(refused, SourceError::Url, "{bad}");
        }
        assert!(Lightwalletd::new("https://lightwalletd.example:443", DEADLINE).is_ok());
    }

    #[test]
    fn a_refusal_keeps_its_kind_and_drops_its_text() {
        for (code, kind) in [
            (Code::DeadlineExceeded, SourceError::Deadline),
            // A connection that was closed is told this way: it is not a deadline.
            (Code::Cancelled, SourceError::Unavailable),
            (Code::Unavailable, SourceError::Unavailable),
            (Code::Internal, SourceError::Unavailable),
            (Code::Unknown, SourceError::Unavailable),
            (Code::PermissionDenied, SourceError::Unavailable),
            (Code::NotFound, SourceError::Unavailable),
        ] {
            let error = refused(tonic::Status::new(code, "at lightwalletd.example key=1"));
            assert_eq!(error, kind, "{code:?}");
            let shown = format!("{error} {error:?}");
            assert!(
                !shown.contains("example") && !shown.contains("key"),
                "{shown}"
            );
        }
    }

    #[test]
    fn a_mempool_answer_is_ids_of_32_bytes_up_to_a_bound() {
        assert_eq!(mempool_id(&[7; 32], 0), Ok([7; 32]));
        assert_eq!(mempool_id(&[7; 32], MAX_MEMPOOL - 1), Ok([7; 32]));
        assert_eq!(
            mempool_id(&[7; 32], MAX_MEMPOOL),
            Err(SourceError::Answer("mempool size"))
        );
        for size in [0, 31, 33, 64] {
            assert_eq!(
                mempool_id(&vec![7; size], 0),
                Err(SourceError::Answer("transaction id")),
                "{size}"
            );
        }
    }

    #[tokio::test]
    async fn neither_the_client_nor_its_errors_show_the_address() {
        installed();
        // Nothing listens at port 1.
        let server = Lightwalletd::new("https://127.0.0.1:1/key-in-path", DEADLINE).unwrap();
        let error = server.tip().await.unwrap_err();
        let shown = format!("{server:?} {error:?} {error}");
        assert!(
            !shown.contains("key-in-path") && !shown.contains("127.0.0.1"),
            "{shown}"
        );
    }

    /// A server that takes the connection and never says a word. Every question ends at the
    /// deadline. A question that lost its deadline fails here by name instead of hanging.
    #[tokio::test]
    async fn every_question_to_a_silent_server_ends_at_the_deadline() {
        installed();
        // Connections wait in the queue of a listener that never accepts.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let server = Lightwalletd::new(&url, DEADLINE).unwrap();

        let started = Instant::now();
        let asked = tokio::time::timeout(SOON, async {
            assert_eq!(server.tip().await, Err(SourceError::Deadline));
            assert_eq!(
                server.transaction(&[1; 32]).await,
                Err(SourceError::Deadline)
            );
            assert_eq!(server.mempool().await, Err(SourceError::Deadline));
            assert_eq!(
                server.birthday(4_200_000).await.unwrap_err(),
                SourceError::Deadline
            );
        });
        assert!(asked.await.is_ok(), "a question has no deadline");
        assert!(started.elapsed() >= DEADLINE);
        drop(listener);
    }

    #[tokio::test]
    async fn a_birthday_before_the_first_block_is_not_asked() {
        installed();
        let server = Lightwalletd::new("https://127.0.0.1:1", DEADLINE).unwrap();
        assert_eq!(
            server.birthday(0).await.unwrap_err(),
            SourceError::Answer("birthday height")
        );
    }

    /// An empty tree of notes, as a server writes it.
    const EMPTY_TREE: &str = "000000";

    fn state(network: &str, height: u64) -> TreeState {
        TreeState {
            network: network.to_owned(),
            height,
            hash: "00".repeat(32),
            time: 0,
            sapling_tree: EMPTY_TREE.to_owned(),
            orchard_tree: EMPTY_TREE.to_owned(),
            ironwood_tree: EMPTY_TREE.to_owned(),
        }
    }

    #[test]
    fn a_birthday_of_another_height_or_network_is_refused() {
        let birthday = birthday_at(state("test", 4_199_999), 4_199_999).unwrap();
        assert_eq!(u32::from(birthday.height()), 4_200_000);
        for (network, height) in [
            ("main", 4_199_999),
            ("", 4_199_999),
            ("test", 4_249_999),
            ("test", 4_200_000),
            ("test", 4_199_998),
            ("test", 0),
            ("test", u64::MAX),
            ("test", 4_199_999 + (1 << 32)),
        ] {
            assert_eq!(
                birthday_at(state(network, height), 4_199_999).unwrap_err(),
                SourceError::Answer("tree state"),
                "{network} {height}"
            );
        }
    }

    /// The tripwire of `pay-core`, on the wire: this client takes the process provider, so a peer
    /// that knows the hybrid group gets it, and a peer whose certificate nobody signed gets nothing.
    #[tokio::test]
    async fn the_client_negotiates_the_hybrid_group_and_checks_the_certificate() {
        installed();
        let key = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
        let provider = rustls::crypto::CryptoProvider::get_default()
            .unwrap()
            .clone();
        let pkcs8 = rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![key.cert.der().clone()], pkcs8.into())
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let config = Arc::new(config);

        for trusted in [true, false] {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("https://{}", listener.local_addr().unwrap());
            let config = config.clone();
            // The handshake, and then the connection is closed: no answer to any question.
            let thread = std::thread::spawn(move || {
                // A client that never connects fails the test instead of holding it.
                listener.set_nonblocking(true).unwrap();
                let waited = std::time::Instant::now();
                let stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(_) if waited.elapsed() < Duration::from_secs(10) => {
                            std::thread::sleep(Duration::from_millis(10));
                        }
                        Err(_) => return None,
                    }
                };
                stream.set_nonblocking(false).unwrap();
                let mut stream = stream;
                let mut tls = rustls::ServerConnection::new(config).unwrap();
                while tls.is_handshaking() {
                    if tls.complete_io(&mut stream).is_err() {
                        return None;
                    }
                }
                tls.negotiated_key_exchange_group()
                    .map(|group| group.name())
            });
            let mut tls = Lightwalletd::trust();
            if trusted {
                tls = tls.ca_certificate(tonic::transport::Certificate::from_pem(key.cert.pem()));
            }
            let server = Lightwalletd::build(&url, SOON, tls).unwrap();
            assert_eq!(server.tip().await, Err(SourceError::Unavailable));
            let group = thread.join().unwrap();
            if trusted {
                assert_eq!(group, Some(rustls::NamedGroup::X25519MLKEM768));
            } else {
                assert_eq!(group, None);
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // A server on this machine that answers, so what the client makes of an answer is tested on
    // the wire and not only in the helpers.

    use prost::Message;
    use zcash_client_backend::proto::compact_formats::CompactTx;
    use zcash_client_backend::proto::service::RawTransaction;

    use crate::source::{Place, MAX_TRANSACTION_BYTES};

    /// What the test server says to one method: the messages of the answer and the status that
    /// ends it. Without a status the answer is never ended.
    #[derive(Clone)]
    struct Said {
        messages: Vec<Vec<u8>>,
        status: Option<u32>,
    }

    fn one(message: impl Message) -> Said {
        Said {
            messages: vec![message.encode_to_vec()],
            status: Some(0),
        }
    }

    fn ends_with(code: Code) -> Said {
        Said {
            messages: Vec::new(),
            status: Some(code as u32),
        }
    }

    /// What the product trusts, and one certificate more.
    fn also(trusted: tonic::transport::Certificate) -> ClientTlsConfig {
        Lightwalletd::trust().ca_certificate(trusted)
    }

    type Script = std::collections::HashMap<&'static str, Said>;
    type Asked = Arc<std::sync::Mutex<Vec<(String, Vec<u8>)>>>;

    fn tip_is(height: u64) -> Said {
        one(BlockId {
            height,
            hash: Vec::new(),
        })
    }

    /// A client of a TLS server on this machine that answers each method as `script` says and
    /// every other method as not implemented, and what the server was asked.
    async fn answering(script: Script, deadline: Duration) -> (Lightwalletd, Asked) {
        let (url, trusted, asked) = serving(script).await;
        let client = Lightwalletd::build(&url, deadline, also(trusted)).unwrap();
        (client, asked)
    }

    /// The server alone: its address, its certificate and what it was asked.
    async fn serving(script: Script) -> (String, tonic::transport::Certificate, Asked) {
        installed();
        let key = rcgen::generate_simple_self_signed(["127.0.0.1".to_owned()]).unwrap();
        let provider = rustls::crypto::CryptoProvider::get_default()
            .unwrap()
            .clone();
        let pkcs8 = rustls::pki_types::PrivatePkcs8KeyDer::from(key.signing_key.serialize_der());
        let mut config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![key.cert.der().clone()], pkcs8.into())
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("https://{}", listener.local_addr().unwrap());
        let asked = Asked::default();
        let heard = asked.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (acceptor, script, heard) = (acceptor.clone(), script.clone(), heard.clone());
                tokio::spawn(async move {
                    let Ok(tls) = acceptor.accept(stream).await else {
                        return;
                    };
                    let Ok(mut connection) = h2::server::handshake(tls).await else {
                        return;
                    };
                    while let Some(Ok((request, respond))) = connection.accept().await {
                        tokio::spawn(answer(request, respond, script.clone(), heard.clone()));
                    }
                });
            }
        });
        (
            url,
            tonic::transport::Certificate::from_pem(key.cert.pem()),
            asked,
        )
    }

    async fn answer(
        request: http::Request<h2::RecvStream>,
        mut respond: h2::server::SendResponse<bytes::Bytes>,
        script: Script,
        heard: Asked,
    ) {
        let path = request.uri().path().to_owned();
        let method = path.rsplit('/').next().unwrap_or_default().to_owned();
        let mut body = request.into_body();
        let mut question = Vec::new();
        while let Some(Ok(part)) = body.data().await {
            let _ = body.flow_control().release_capacity(part.len());
            question.extend_from_slice(&part);
        }
        // Without the five bytes that frame a message.
        let question = question.get(5..).unwrap_or_default().to_vec();
        heard.lock().unwrap().push((method.clone(), question));
        let said = script.get(method.as_str()).cloned();
        let said = said.unwrap_or_else(|| ends_with(Code::Unimplemented));
        let head = http::Response::builder()
            .status(200)
            .header("content-type", "application/grpc")
            .body(())
            .unwrap();
        let Ok(mut send) = respond.send_response(head, false) else {
            return;
        };
        let mut framed = Vec::new();
        for message in &said.messages {
            framed.push(0);
            framed.extend_from_slice(&u32::try_from(message.len()).unwrap().to_be_bytes());
            framed.extend_from_slice(message);
        }
        let _ = send.send_data(framed.into(), false);
        match said.status {
            Some(code) => {
                let mut trailers = http::HeaderMap::new();
                trailers.insert("grpc-status", code.into());
                let _ = send.send_trailers(trailers);
            }
            None => std::future::pending::<()>().await,
        }
    }

    #[tokio::test]
    async fn the_tip_a_server_answers_is_a_height_of_32_bits_above_zero() {
        let refused = Err(SourceError::Answer("tip height"));
        for (raw, tip) in [
            (4_200_000, Ok(4_200_000)),
            (1, Ok(1)),
            (u64::from(u32::MAX), Ok(u32::MAX)),
            (0, refused.clone()),
            (u64::from(u32::MAX) + 1, refused.clone()),
            ((1 << 32) + 4_200_000, refused.clone()),
            (u64::MAX, refused.clone()),
        ] {
            let script = Script::from([("GetLatestBlock", tip_is(raw))]);
            let (server, asked) = answering(script, SOON).await;
            assert_eq!(server.tip().await, tip, "{raw}");
            assert_eq!(asked.lock().unwrap().len(), 1);
        }
    }

    #[tokio::test]
    async fn the_transaction_a_server_answers_is_placed_or_refused() {
        const TIP: u64 = 4_200_010;
        let id: [u8; 32] = std::array::from_fn(|at| u8::try_from(at).unwrap() + 1);
        let refused = |what| Err(SourceError::Answer(what));
        let at = |place| {
            Ok(Some(Found {
                bytes: vec![1, 2, 3],
                place,
            }))
        };
        for (height, expected) in [
            (4_200_000, at(Place::Mined(4_200_000))),
            (TIP, at(Place::Mined(4_200_010))),
            (1, at(Place::Mined(1))),
            (0, at(Place::Mempool)),
            (u64::MAX, at(Place::NotOnChain)),
            (TIP + 1, refused("mined above the tip")),
            (u64::from(u32::MAX), refused("mined above the tip")),
            (u64::from(u32::MAX) + 1, refused("mined height")),
            ((1 << 32) + 4_200_000, refused("mined height")),
            (u64::MAX - 1, refused("mined height")),
        ] {
            let raw = RawTransaction {
                data: vec![1, 2, 3],
                height,
            };
            let script = Script::from([
                ("GetTransaction", one(raw)),
                ("GetLatestBlock", tip_is(TIP)),
            ]);
            let (server, asked) = answering(script, SOON).await;
            assert_eq!(server.transaction(&id).await, expected, "{height}");
            // The id goes out as it was given, and the tip is asked after the transaction.
            let asked = asked.lock().unwrap();
            let methods: Vec<&str> = asked.iter().map(|(method, _)| method.as_str()).collect();
            assert_eq!(methods, ["GetTransaction", "GetLatestBlock"]);
            let filter = TxFilter::decode(&asked[0].1[..]).unwrap();
            assert_eq!(filter.hash, id);
            assert_eq!((filter.block, filter.index), (None, 0));
        }
    }

    #[tokio::test]
    async fn the_bytes_a_server_answers_are_bounded() {
        for (size, expected) in [
            (0, Some(SourceError::Answer("empty transaction"))),
            (MAX_TRANSACTION_BYTES, None),
            (
                MAX_TRANSACTION_BYTES + 1,
                Some(SourceError::Answer("transaction size")),
            ),
        ] {
            let raw = RawTransaction {
                data: vec![7; size],
                height: 4_200_000,
            };
            let script = Script::from([
                ("GetTransaction", one(raw)),
                ("GetLatestBlock", tip_is(4_200_000)),
            ]);
            let (server, _) = answering(script, SOON).await;
            let answered = server.transaction(&[1; 32]).await;
            assert_eq!(answered.as_ref().err(), expected.as_ref(), "{size}");
            if let Ok(found) = answered {
                assert_eq!(found.map(|found| found.bytes.len()), Some(size));
            }
        }
        // The bound is the size of the largest block, whatever name the constant has.
        assert_eq!(MAX_TRANSACTION_BYTES, 2_000_000);
    }

    #[tokio::test]
    async fn a_transaction_the_server_does_not_know_is_none_and_a_refusal_is_an_error() {
        for (code, expected) in [
            (Code::NotFound, Ok(None)),
            (Code::DeadlineExceeded, Err(SourceError::Deadline)),
            (Code::Internal, Err(SourceError::Unavailable)),
            (Code::Unknown, Err(SourceError::Unavailable)),
            (Code::Unimplemented, Err(SourceError::Unavailable)),
        ] {
            let script = Script::from([
                ("GetTransaction", ends_with(code)),
                ("GetLatestBlock", tip_is(4_200_000)),
            ]);
            let (server, _) = answering(script, SOON).await;
            assert_eq!(server.transaction(&[1; 32]).await, expected, "{code:?}");
        }
        // A transaction that is there, from a server whose tip cannot be believed.
        let raw = RawTransaction {
            data: vec![1],
            height: 5,
        };
        let script = Script::from([("GetTransaction", one(raw)), ("GetLatestBlock", tip_is(0))]);
        let (server, _) = answering(script, SOON).await;
        assert_eq!(
            server.transaction(&[1; 32]).await,
            Err(SourceError::Answer("tip height"))
        );
        // The tip itself refused.
        let script = Script::from([("GetLatestBlock", ends_with(Code::NotFound))]);
        let (server, _) = answering(script, SOON).await;
        assert_eq!(server.tip().await, Err(SourceError::Unavailable));
    }

    fn mempool_of(ids: &[Vec<u8>]) -> Said {
        Said {
            messages: ids
                .iter()
                .map(|id| {
                    CompactTx {
                        txid: id.clone(),
                        ..Default::default()
                    }
                    .encode_to_vec()
                })
                .collect(),
            status: Some(0),
        }
    }

    #[tokio::test]
    async fn the_mempool_a_server_answers_is_ids_of_32_bytes_up_to_the_bound() {
        let ids = vec![vec![1; 32], vec![2; 32], vec![3; 32]];
        let (server, _) = answering(Script::from([("GetMempoolTx", mempool_of(&ids))]), SOON).await;
        assert_eq!(server.mempool().await, Ok(vec![[1; 32], [2; 32], [3; 32]]));

        let (server, _) = answering(Script::from([("GetMempoolTx", mempool_of(&[]))]), SOON).await;
        assert_eq!(server.mempool().await, Ok(Vec::new()));

        for size in [0, 31, 33] {
            let ids = vec![vec![1; 32], vec![2; size]];
            let (server, _) =
                answering(Script::from([("GetMempoolTx", mempool_of(&ids))]), SOON).await;
            assert_eq!(
                server.mempool().await,
                Err(SourceError::Answer("transaction id")),
                "{size}"
            );
        }

        // The number itself, so a larger bound is noticed before anything is made of its size.
        assert_eq!(MAX_MEMPOOL, 100_000);
        let full = vec![vec![7; 32]; MAX_MEMPOOL];
        let (server, _) =
            answering(Script::from([("GetMempoolTx", mempool_of(&full))]), SOON).await;
        assert_eq!(server.mempool().await.map(|ids| ids.len()), Ok(MAX_MEMPOOL));
        let more = vec![vec![7; 32]; MAX_MEMPOOL + 1];
        let (server, _) =
            answering(Script::from([("GetMempoolTx", mempool_of(&more))]), SOON).await;
        assert_eq!(
            server.mempool().await,
            Err(SourceError::Answer("mempool size"))
        );

        let mut refused = mempool_of(&[vec![1; 32]]);
        refused.status = Some(Code::Internal as u32);
        let (server, _) = answering(Script::from([("GetMempoolTx", refused)]), SOON).await;
        assert_eq!(server.mempool().await, Err(SourceError::Unavailable));
    }

    /// A server that begins an answer and never ends it: the deadline covers the answer to its
    /// last byte, not only the connection.
    #[tokio::test]
    async fn an_answer_that_never_ends_is_ended_at_the_deadline() {
        let open = |mut said: Said| {
            said.status = None;
            said
        };
        let raw = RawTransaction {
            data: vec![1],
            height: 5,
        };
        let script = Script::from([
            ("GetLatestBlock", open(tip_is(4_200_000))),
            ("GetTransaction", open(one(raw))),
            ("GetMempoolTx", open(mempool_of(&[vec![1; 32]]))),
            ("GetTreeState", open(one(TreeState::default()))),
        ]);
        let (server, _) = answering(script, DEADLINE).await;
        // The connection is made before the clock of the test starts.
        let _ = server.tip().await;
        let started = Instant::now();
        assert_eq!(server.tip().await, Err(SourceError::Deadline));
        assert_eq!(
            server.transaction(&[1; 32]).await,
            Err(SourceError::Deadline)
        );
        assert_eq!(server.mempool().await, Err(SourceError::Deadline));
        assert_eq!(
            server.birthday(4_200_000).await.unwrap_err(),
            SourceError::Deadline
        );
        assert!(started.elapsed() >= DEADLINE * 4);
        assert!(started.elapsed() < SOON, "{:?}", started.elapsed());
    }

    fn tree_state(height: u64) -> TreeState {
        TreeState {
            network: "test".to_owned(),
            height,
            hash: "11".repeat(32),
            ..Default::default()
        }
    }

    /// A tree is written as its left leaf, its right leaf and its parents. One with a right leaf or a
    /// parent and no left leaf is no tree of a chain.
    #[tokio::test]
    async fn a_tree_without_its_left_leaf_is_refused() {
        let leaf = "00".repeat(32);
        let forms = [
            format!("0001{leaf}00"),
            format!("000001{}", format_args!("01{leaf}")),
        ];
        for form in forms {
            for pool in 0..3 {
                let mut state = tree_state(4_199_999);
                match pool {
                    0 => state.sapling_tree = form.clone(),
                    1 => state.orchard_tree = form.clone(),
                    _ => state.ironwood_tree = form.clone(),
                }
                let script = Script::from([("GetTreeState", one(state))]);
                let (server, _) = answering(script, SOON).await;
                assert_eq!(
                    server.birthday(4_200_000).await.unwrap_err(),
                    SourceError::Answer("tree state"),
                    "{form} in pool {pool}"
                );
            }
        }
    }

    #[tokio::test]
    async fn the_birthday_is_the_state_before_the_height_asked() {
        let script = Script::from([("GetTreeState", one(tree_state(4_199_999)))]);
        let (server, asked) = answering(script, SOON).await;
        let birthday = server.birthday(4_200_000).await.unwrap();
        assert_eq!(u32::from(birthday.height()), 4_200_000);
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked[0].0, "GetTreeState");
        let block = BlockId::decode(&asked[0].1[..]).unwrap();
        assert_eq!((block.height, block.hash), (4_199_999, Vec::new()));

        for (what, state) in [
            (
                "no hash",
                TreeState {
                    hash: String::new(),
                    ..tree_state(4_199_999)
                },
            ),
            (
                "a hash of 31 bytes",
                TreeState {
                    hash: "11".repeat(31),
                    ..tree_state(4_199_999)
                },
            ),
            ("a height of more than 32 bits", tree_state(1 << 32)),
            (
                "a tree that is no tree",
                TreeState {
                    orchard_tree: "zz".to_owned(),
                    ..tree_state(4_199_999)
                },
            ),
            (
                "a tree cut short",
                TreeState {
                    ironwood_tree: "01".to_owned(),
                    ..tree_state(4_199_999)
                },
            ),
        ] {
            let (server, _) = answering(Script::from([("GetTreeState", one(state))]), SOON).await;
            assert_eq!(
                server.birthday(4_200_000).await.unwrap_err(),
                SourceError::Answer("tree state"),
                "{what}"
            );
        }

        let (server, _) = answering(
            Script::from([("GetTreeState", ends_with(Code::NotFound))]),
            SOON,
        )
        .await;
        assert_eq!(
            server.birthday(4_200_000).await.unwrap_err(),
            SourceError::Unavailable
        );
    }

    /// The server is asked for the state at one height and answers with the state at another.
    #[tokio::test]
    async fn a_birthday_at_another_height_than_the_one_asked_is_refused() {
        for answered in [1, 4_199_998, 4_200_000, 4_300_000] {
            let script = Script::from([("GetTreeState", one(tree_state(answered)))]);
            let (server, _) = answering(script, SOON).await;
            let birthday = server.birthday(4_200_000).await;
            assert!(
                birthday.is_err(),
                "asked for the state at 4199999, took the state at {answered}: birthday {:?}",
                birthday.map(|birthday| u32::from(birthday.height()))
            );
        }
    }

    /// A server whose certificate no authority of the web signed is not talked to by the client
    /// the product makes, whatever it would answer.
    #[tokio::test]
    async fn the_client_of_the_product_does_not_trust_a_certificate_of_this_machine() {
        let script = Script::from([("GetLatestBlock", tip_is(4_200_000))]);
        let (url, trusted, asked) = serving(script).await;
        let trusting = Lightwalletd::build(&url, SOON, also(trusted)).unwrap();
        assert_eq!(trusting.tip().await, Ok(4_200_000));
        // The same server, through the way the product builds its client.
        let product = Lightwalletd::new(&url, SOON).unwrap();
        assert_eq!(product.tip().await, Err(SourceError::Unavailable));
        assert_eq!(asked.lock().unwrap().len(), 1);
    }
}
