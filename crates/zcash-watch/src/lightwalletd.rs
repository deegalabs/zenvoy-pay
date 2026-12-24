//! The one client of a lightwalletd server.
//!
//! The channel takes the TLS provider of the process (`pay_core::tls`) and the web's certificate
//! authorities. Every question ends at the deadline of the client, in one place (`within`).
//!
//! The blocks it gives are bounded in number and in bytes, and each part has the length its type
//! has. Whether they follow each other and the wallet is checked by [`check`](crate::check).

use std::future::Future;
use std::ops::RangeInclusive;
use std::time::Duration;

use prost::Message;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use tonic::Code;
use zcash_client_backend::data_api::AccountBirthday;
use zcash_client_backend::proto::compact_formats::CompactBlock;
use zcash_client_backend::proto::service::{
    compact_tx_streamer_client::CompactTxStreamerClient, BlockId, BlockRange, ChainSpec,
    GetMempoolTxRequest, TreeState, TxFilter,
};

use crate::blocks::{chain_state, formed, BlockFeed, HASH_BYTES, MAX_BYTES};
use crate::source::{found, tip_height, ChainSource, Found, SourceError, TXID_BYTES};

/// The most transactions read from one mempool answer. A server that sends more is not followed
/// further: the deadline would end the call anyway, and the list is held in memory.
const MAX_MEMPOOL: usize = 100_000;

/// The most bytes of one message with a compact block: 1 MiB. It rests on a server that leaves out
/// the transactions without a shielded part when no pool is named: a shielded input or output takes
/// less than a fifth of its bytes in compact form, so a full block of 2 MB is below the limit then.
/// From a server that lists every transaction a full block can be above it, and the blocks of that
/// height are [`SourceError::Unavailable`] for every size of a step. The other answers keep the
/// limit of the library, since a transaction can have 2 MB.
const MAX_BLOCK_MESSAGE: usize = 1024 * 1024;

/// The most transactions of one block. A block of 2 MB has room for fewer: the smallest
/// transaction with an input and an output has 75 bytes.
const MAX_BLOCK_TRANSACTIONS: usize = 27_000;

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
        // After the host there is a port number or nothing: the library drops any other text.
        let named = endpoint.uri().authority().ok_or(SourceError::Url)?;
        let after = named.as_str().strip_prefix(named.host());
        let port = named.port().map(|port| format!(":{port}"));
        if after != Some(port.as_deref().unwrap_or_default()) {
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
            birthday_at(&self.ask_state(before).await?, before)
        })
        .await
    }

    async fn ask_state(&self, height: u32) -> Result<TreeState, SourceError> {
        let mut client = self.client.clone();
        let state = client.get_tree_state(block_id(height)).await;
        Ok(state.map_err(refused)?.into_inner())
    }

    /// What `keep` makes of each block of these heights. The answer is not read further once it has
    /// more blocks than were asked or more bytes than [`MAX_BYTES`], or once a block is refused. A
    /// message above [`MAX_BLOCK_MESSAGE`] is not read at all, and ends the answer as
    /// [`SourceError::Unavailable`]: fewer blocks would not make it smaller.
    async fn ask_blocks<T>(
        &self,
        heights: RangeInclusive<u32>,
        mut keep: impl FnMut(CompactBlock) -> Result<T, SourceError>,
    ) -> Result<Vec<T>, SourceError> {
        let most = heights.clone().count();
        let client = self.client.clone();
        let mut client = client.max_decoding_message_size(MAX_BLOCK_MESSAGE);
        let range = BlockRange {
            start: Some(block_id(*heights.start())),
            end: Some(block_id(*heights.end())),
            // No pool is named: a server answers with the shielded ones.
            pool_types: Vec::new(),
        };
        let mut stream = client
            .get_block_range(range)
            .await
            .map_err(refused)?
            .into_inner();
        let mut bytes = 0_usize;
        let mut kept = Vec::new();
        while let Some(block) = stream.message().await.map_err(refused)? {
            if kept.len() >= most {
                return Err(SourceError::TooMuch);
            }
            if block.vtx.len() > MAX_BLOCK_TRANSACTIONS {
                return Err(SourceError::Answer("transactions of a block"));
            }
            bytes = bytes.saturating_add(block.encoded_len());
            if bytes > MAX_BYTES {
                return Err(SourceError::TooMuch);
            }
            kept.push(keep(block)?);
        }
        Ok(kept)
    }
}

fn block_id(height: u32) -> BlockId {
    BlockId {
        height: u64::from(height),
        hash: Vec::new(),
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

impl BlockFeed for Lightwalletd {
    async fn blocks(&self, heights: RangeInclusive<u32>) -> Result<Vec<CompactBlock>, SourceError> {
        self.within(self.ask_blocks(heights, |mut block| {
            formed(&block).map_err(|_| SourceError::Answer("block"))?;
            // Transparent parts were not asked for, and nothing here reads them.
            for transaction in &mut block.vtx {
                transaction.vin = Vec::new();
                transaction.vout = Vec::new();
                transaction.pq_vin = Vec::new();
                transaction.pq_vout = Vec::new();
            }
            Ok(block)
        }))
        .await
    }

    async fn tree_state(&self, height: u32) -> Result<TreeState, SourceError> {
        self.within(self.ask_state(height)).await
    }

    async fn hashes(
        &self,
        heights: RangeInclusive<u32>,
    ) -> Result<Vec<(u32, [u8; HASH_BYTES])>, SourceError> {
        self.within(self.ask_blocks(heights.clone(), |block| {
            let at = u32::try_from(block.height).ok();
            let at = at.filter(|at| heights.contains(at));
            let hash = <[u8; HASH_BYTES]>::try_from(block.hash.as_slice()).ok();
            at.zip(hash).ok_or(SourceError::Answer("block hash"))
        }))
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

/// The birthday a state of the chain gives, when it is the state that was asked. A state of another
/// height would start the scan of an account somewhere else than its owner chose.
fn birthday_at(state: &TreeState, asked: u32) -> Result<AccountBirthday, SourceError> {
    Ok(AccountBirthday::from_parts(
        chain_state(state, asked)?,
        None,
    ))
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
            "https://lightwalletd.example:",
            "https://lightwalletd.example:x",
            "https://lightwalletd.example:65536",
            "https://[::1]x:443",
            "https://[::1].example:443",
            "https://[::1]x",
            "https://[::1]:",
            "",
        ] {
            let refused = Lightwalletd::new(bad, DEADLINE).unwrap_err();
            assert_eq!(refused, SourceError::Url, "{bad}");
        }
        for good in [
            "https://lightwalletd.example:443",
            "https://lightwalletd.example",
            "https://[::1]:443",
        ] {
            assert!(Lightwalletd::new(good, DEADLINE).is_ok(), "{good}");
        }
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
            feed_ends_at_the_deadline(&server).await;
        });
        assert!(asked.await.is_ok(), "a question has no deadline");
        assert!(started.elapsed() >= DEADLINE);
        drop(listener);
    }

    async fn feed_ends_at_the_deadline(server: &Lightwalletd) {
        let late = SourceError::Deadline;
        let blocks = server.blocks(4_200_000..=4_200_009).await;
        assert_eq!(blocks.unwrap_err(), late);
        let state = server.tree_state(4_200_000).await;
        assert_eq!(state.unwrap_err(), late);
        let hashes = server.hashes(4_199_975..=4_199_999).await;
        assert_eq!(hashes.unwrap_err(), late);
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
        let birthday = birthday_at(&state("test", 4_199_999), 4_199_999).unwrap();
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
                birthday_at(&state(network, height), 4_199_999).unwrap_err(),
                SourceError::Answer("tree state"),
                "{network} {height}"
            );
        }
    }

    /// The tripwire of `pay-core`, on the wire: this client takes the process provider, so a peer
    /// that knows the hybrid group gets it, and a peer whose certificate nobody signed gets
    /// nothing.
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

    use zcash_client_backend::proto::compact_formats::{
        ChainMetadata, CompactOrchardAction, CompactPqTxOut, CompactSaplingOutput,
        CompactSaplingSpend, CompactTx, CompactTxIn, TxOut,
    };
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
            ("GetBlockRange", open(chain_of(&[block(4_199_999)]))),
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
        let feed = tokio::time::timeout(SOON, feed_ends_at_the_deadline(&server));
        assert!(feed.await.is_ok(), "a question has no deadline");
        assert!(started.elapsed() >= DEADLINE * 7);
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

    /// A tree is written as its left leaf, its right leaf and its parents. One with a right leaf or
    /// a parent and no left leaf is no tree of a chain.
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

    /// A block with one transaction that has one part of each kind.
    fn block(height: u64) -> CompactBlock {
        let action = || CompactOrchardAction {
            nullifier: vec![1; 32],
            cmx: vec![2; 32],
            ephemeral_key: vec![3; 32],
            ciphertext: vec![4; 52],
        };
        let output = CompactSaplingOutput {
            cmu: vec![5; 32],
            ephemeral_key: vec![6; 32],
            ciphertext: vec![7; 52],
        };
        CompactBlock {
            height,
            hash: hash_of(height).to_vec(),
            prev_hash: hash_of(height - 1).to_vec(),
            vtx: vec![CompactTx {
                index: 1,
                txid: vec![8; 32],
                spends: vec![CompactSaplingSpend { nf: vec![9; 32] }],
                outputs: vec![output],
                actions: vec![action()],
                ironwood_actions: vec![action()],
                ..Default::default()
            }],
            chain_metadata: Some(ChainMetadata::default()),
            ..Default::default()
        }
    }

    /// A hash that is another one when it is read backwards.
    fn hash_of(height: u64) -> [u8; 32] {
        let mut hash = [0xab; 32];
        hash[..8].copy_from_slice(&height.to_le_bytes());
        hash
    }

    fn chain_of(blocks: &[CompactBlock]) -> Said {
        Said {
            messages: blocks.iter().map(Message::encode_to_vec).collect(),
            status: Some(0),
        }
    }

    /// The blocks, and then nothing: what is refused is refused before the answer ends.
    fn unended(blocks: &[CompactBlock]) -> Script {
        let mut said = chain_of(blocks);
        said.status = None;
        Script::from([("GetBlockRange", said)])
    }

    /// The answer to a question that has to end by itself.
    async fn soon<T>(question: impl Future<Output = T>) -> T {
        tokio::time::timeout(SOON, question).await.unwrap()
    }

    fn range_asked(asked: &Asked) -> (u64, u64) {
        let asked = asked.lock().unwrap();
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].0, "GetBlockRange");
        let range = BlockRange::decode(&asked[0].1[..]).unwrap();
        assert_eq!(range.pool_types, Vec::<i32>::new());
        (range.start.unwrap().height, range.end.unwrap().height)
    }

    #[tokio::test]
    async fn the_blocks_a_server_answers_are_read_without_their_transparent_parts() {
        let plain = [block(4_200_000), block(4_200_001)];
        let mut given = plain.clone();
        given[1].vtx[0].vin.push(CompactTxIn {
            prevout_txid: vec![1; 32],
            prevout_index: 0,
        });
        given[1].vtx[0].vout.push(TxOut {
            value: 1,
            script_pub_key: vec![1; 25],
        });
        given[1].vtx[0].pq_vin.push(CompactTxIn {
            prevout_txid: vec![1; 32],
            prevout_index: 0,
        });
        given[1].vtx[0].pq_vout.push(CompactPqTxOut {
            value: 1,
            ..Default::default()
        });
        let script = Script::from([("GetBlockRange", chain_of(&given))]);
        let (server, asked) = answering(script, SOON).await;
        // An answer that ends early is an answer.
        let blocks = server.blocks(4_200_000..=4_200_009).await.unwrap();
        assert_eq!(blocks, plain);
        assert_eq!(range_asked(&asked), (4_200_000, 4_200_009));

        let mut broken = chain_of(&plain);
        broken.status = Some(Code::Internal as u32);
        let script = Script::from([("GetBlockRange", broken)]);
        let (server, _) = answering(script, SOON).await;
        let blocks = server.blocks(4_200_000..=4_200_009).await;
        assert_eq!(blocks.unwrap_err(), SourceError::Unavailable);
    }

    #[tokio::test]
    async fn more_blocks_than_were_asked_are_not_read() {
        let three = [block(4_200_000), block(4_200_001), block(4_200_002)];
        let (server, _) = answering(unended(&three), SOON / 5).await;
        let blocks = soon(server.blocks(4_200_000..=4_200_001)).await;
        assert_eq!(blocks.unwrap_err(), SourceError::TooMuch);
    }

    /// The largest message with a block that the client reads.
    const MESSAGE: usize = 1024 * 1024;

    /// A block of `bytes` bytes.
    fn sized(height: u64, bytes: usize) -> CompactBlock {
        let mut block = block(height);
        block.vtx[0].vout.push(TxOut {
            value: 1,
            script_pub_key: vec![1; bytes - 1_000],
        });
        let missing = bytes - block.encoded_len();
        let script = &mut block.vtx[0].vout[0].script_pub_key;
        script.resize(script.len() + missing, 1);
        assert_eq!(block.encoded_len(), bytes);
        block
    }

    /// The bytes are counted as they come, with the parts that are not kept.
    #[tokio::test]
    async fn the_bytes_of_an_answer_with_blocks_are_bounded_while_it_is_read() {
        assert_eq!(MAX_BYTES, 32 * MESSAGE);
        let asked = 4_200_000..=4_200_039;
        let mut blocks: Vec<CompactBlock> =
            (0..32).map(|at| sized(4_200_000 + at, MESSAGE)).collect();
        let script = || Script::from([("GetBlockRange", chain_of(&blocks))]);
        let (server, _) = answering(script(), SOON).await;
        assert_eq!(server.blocks(asked.clone()).await.unwrap().len(), 32);
        assert_eq!(server.hashes(asked.clone()).await.unwrap().len(), 32);

        blocks.push(block(4_200_032));
        let (server, _) = answering(unended(&blocks), SOON / 2).await;
        let more = soon(server.blocks(asked.clone())).await;
        assert_eq!(more.unwrap_err(), SourceError::TooMuch);
        let more = soon(server.hashes(asked)).await;
        assert_eq!(more.unwrap_err(), SourceError::TooMuch);
    }

    #[tokio::test]
    async fn a_message_with_more_than_a_block_can_have_is_not_read() {
        let at = 4_200_000..=4_200_000;
        for (bytes, read) in [(MESSAGE, true), (MESSAGE + 1, false)] {
            let script = Script::from([("GetBlockRange", chain_of(&[sized(4_200_000, bytes)]))]);
            let (server, _) = answering(script, SOON).await;
            let blocks = server.blocks(at.clone()).await;
            assert_eq!(blocks.is_ok(), read, "{bytes}: {:?}", blocks.err());
            if let Err(error) = blocks {
                assert_eq!(error, SourceError::Unavailable);
            }
            let hashes = server.hashes(at.clone()).await;
            assert_eq!(hashes.is_ok(), read, "{bytes}: {hashes:?}");
        }
    }

    #[tokio::test]
    async fn a_block_with_more_transactions_than_a_block_can_have_is_refused() {
        let at = 4_200_000..=4_200_000;
        for (count, read) in [(27_000, true), (27_001, false)] {
            let mut full = block(4_200_000);
            full.vtx = vec![CompactTx::default(); count];
            for transaction in &mut full.vtx {
                transaction.txid = vec![7; TXID_BYTES];
            }
            let script = Script::from([("GetBlockRange", chain_of(&[full]))]);
            let (server, _) = answering(script, SOON).await;
            let hashes = server.hashes(at.clone()).await;
            let kept = hashes.map(|hashes| hashes.len());
            let expected = if read {
                Ok(1)
            } else {
                Err(SourceError::Answer("transactions of a block"))
            };
            assert_eq!(kept, expected, "{count}");
        }
    }

    #[tokio::test]
    async fn a_block_with_a_part_of_another_length_is_refused_while_it_is_read() {
        type Edit = fn(&mut CompactBlock);
        let edits: [(&str, Edit); 9] = [
            ("header", |b| b.header = vec![1]),
            ("hash", |b| b.hash.truncate(31)),
            ("previous hash", |b| b.prev_hash.clear()),
            ("sizes", |b| b.chain_metadata = None),
            ("id", |b| b.vtx[0].txid.push(1)),
            ("index", |b| b.vtx[0].index = 1 << 16),
            ("nullifier", |b| b.vtx[0].spends[0].nf.clear()),
            ("key", |b| b.vtx[0].outputs[0].ephemeral_key.clear()),
            ("ciphertext", |b| {
                b.vtx[0].ironwood_actions[0].ciphertext.push(1);
            }),
        ];
        for (what, edit) in edits {
            let mut second = block(4_200_001);
            edit(&mut second);
            let (server, _) = answering(unended(&[block(4_200_000), second]), SOON / 5).await;
            let blocks = soon(server.blocks(4_200_000..=4_200_009)).await;
            assert_eq!(blocks.unwrap_err(), SourceError::Answer("block"), "{what}");
        }
    }

    #[tokio::test]
    async fn the_hashes_are_those_of_the_heights_asked() {
        let blocks: Vec<CompactBlock> = (0..25).map(|at| block(4_199_975 + at)).collect();
        let script = Script::from([("GetBlockRange", chain_of(&blocks))]);
        let (server, asked) = answering(script, SOON).await;
        let hashes = server.hashes(4_199_975..=4_199_999).await.unwrap();
        assert_eq!(range_asked(&asked), (4_199_975, 4_199_999));
        let expected = blocks.iter().map(|b| {
            let height = u32::try_from(b.height).unwrap();
            (height, hash_of(b.height))
        });
        assert_eq!(hashes, expected.collect::<Vec<_>>());
    }

    #[tokio::test]
    async fn hashes_that_were_not_asked_or_are_no_hashes_are_refused() {
        let mut short = block(4_199_980);
        short.hash.truncate(31);
        for (what, given) in [
            ("a hash of 31 bytes", short),
            ("a height above", block(4_200_000)),
            ("a height below", block(4_199_974)),
            ("more than 32 bits", block((1 << 32) + 4_199_980)),
        ] {
            let (server, _) = answering(unended(&[given]), SOON / 5).await;
            assert_eq!(
                soon(server.hashes(4_199_975..=4_199_999)).await,
                Err(SourceError::Answer("block hash")),
                "{what}"
            );
        }
        let (server, _) = answering(unended(&vec![block(4_199_980); 26]), SOON / 5).await;
        let hashes = soon(server.hashes(4_199_975..=4_199_999)).await;
        assert_eq!(hashes, Err(SourceError::TooMuch));
    }

    #[tokio::test]
    async fn the_state_of_a_height_is_asked_and_given_as_it_is() {
        let script = Script::from([("GetTreeState", one(tree_state(4_200_000)))]);
        let (server, asked) = answering(script, SOON).await;
        let state = server.tree_state(4_200_000).await;
        assert_eq!(state, Ok(tree_state(4_200_000)));
        let asked = asked.lock().unwrap().clone();
        assert_eq!(asked.len(), 1);
        let block = BlockId::decode(&asked[0].1[..]).unwrap();
        assert_eq!((block.height, block.hash), (4_200_000, Vec::new()));
    }
}
