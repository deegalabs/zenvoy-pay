//! The one client of a lightwalletd server.
//!
//! The channel takes the TLS provider of the process (`pay_core::tls`) and the web's certificate
//! authorities. Every question ends at the deadline of the client, in one place (`within`).
//!
//! It does not bring a wallet to the tip: the blocks of a sync are answers of the server too, and
//! the step that takes them checks each one before the wallet sees it.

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
fn birthday_at(state: TreeState, asked: u32) -> Result<AccountBirthday, SourceError> {
    if state.network != TEST_NETWORK_NAME || state.height != u64::from(asked) {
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
                let mut stream = listener.accept().unwrap().0;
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
}
