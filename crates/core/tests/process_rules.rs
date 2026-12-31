//! Rules every binary of the workspace follows, checked on the source.
//!
//! A source scan cannot see a dependency's own behaviour or a name built to evade it; review and
//! `cargo deny` cover those.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod common;

const TLS: &str = "crates/core/src/tls.rs";

/// Binaries without a single dependency, so without a TLS client. A binary leaves this list, and
/// installs the provider first, in the change that gives it its first dependency.
const NO_TLS_YET: &[&str] = &["crates/verify-evidence"];

/// How every other `main` starts: it installs the provider and does nothing else if that fails.
const START: &str = "let tls = pay_core::tls::install_tls_provider();
    match tls.context(\"TLS provider\").and_then(|()| run(Cli::parse())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {";

/// What follows the name of each `main` in `src`.
fn mains_in(src: &str) -> Vec<&str> {
    let rest = src.split_inclusive("fn main").scan(0, |at, part| {
        *at += part.len();
        Some(&src[*at..])
    });
    rest.filter(|r| r.trim_start().starts_with('(')).collect()
}

/// Whether a `main`, given what follows its name, starts as it must, prints an error and ends.
fn installs_first(main: &str) -> bool {
    let body = main.split_once('{').map_or("", |(_, body)| body);
    let on_error = body.trim_start().strip_prefix(START);
    let printed = on_error.and_then(|rest| rest.trim_start().strip_prefix("eprintln!("));
    let end = printed.and_then(|rest| rest.split_once(");"));
    end.is_some_and(|(_, end)| {
        let end = end.trim_start().strip_prefix("ExitCode::FAILURE");
        end.is_some_and(|end| end.starts_with("\n        }\n    }\n}"))
    })
}

fn every_main_in(src: &str, holds: fn(&str) -> bool) -> bool {
    mains_in(src).into_iter().all(holds)
}

#[test]
fn every_main_installs_the_tls_provider_first() {
    let mut mains = 0;
    for (path, src) in common::product_sources() {
        if mains_in(&src).is_empty() {
            continue;
        }
        // A build script runs on the build host and ships nothing.
        let Some((package, _)) = path.split_once("/src/") else {
            assert!(path.ends_with("/build.rs"), "{path}: a main outside src");
            continue;
        };
        if NO_TLS_YET.contains(&package) {
            let manifest = common::root().join(package).join("Cargo.toml");
            let found = common::dependencies(&std::fs::read_to_string(manifest).unwrap());
            assert!(found.is_empty(), "{package} has dependencies: {found:?}");
            continue;
        }
        mains += 1;
        assert!(
            every_main_in(&src, installs_first),
            "{path}: main must start with this, then only print the error:\n{START}"
        );
    }
    assert!(mains > 0, "no binary checked");
}

#[test]
fn the_main_check_reads_each_main_to_its_end() {
    assert_eq!(mains_in("pub fn main () { fn main() {} }").len(), 2);
    assert!(mains_in("fn main_loop() {}").is_empty());

    let good = format!(
        "() -> ExitCode {{\n    {START}\n            eprintln!(\"{{e}}\");\n            \
         ExitCode::FAILURE\n        }}\n    }}\n}}\n"
    );
    assert!(installs_first(&good));
    assert!(every_main_in(&format!("fn main{good}"), installs_first));
    let second = format!("fn main{good}mod a {{ fn main() {{}} }}");
    assert!(!every_main_in(&second, installs_first));
    for (from, to) in [
        ("let tls", "start();\n    let tls"),
        ("eprintln!(", "start();\n            eprintln!("),
        ("ExitCode::FAILURE", "start()"),
        ("    }\n}", "    };\n    start()\n}"),
        (".and_then(", ".or("),
    ] {
        assert!(!installs_first(&good.replace(from, to)), "{to}");
    }
}

/// Names by which rustls, reqwest and tonic replace the provider, weaken what a client checks, or
/// write session keys to a file. Each is a part of the longer names, so a renamed method of the
/// same family is found too.
const TLS_NAMES: &[&str] = &[
    "install_default",
    "builder_with_provider",
    "with_provider_and_",
    "builder_with_details",
    "preconfigured",
    "with_protocol_versions",
    "tls_version",
    "TLS12",
    "TLSv1_2",
    "TLS_1_2",
    "crypto::ring",
    "crypto::{",
    "ring::default_provider",
    "CryptoProvider {",
    "danger",
    "with_custom_certificate_verifier",
    "ServerCertVerifier",
    "root_cert",
    "tls_certs",
    "tls_backend",
    "tls_built_in",
    "KeyLog",
    "key_log",
    "keylog",
    "native_tls",
    "kx_groups",
    "ca_certificate",
    "trust_anchor",
    "with_native_roots",
    "with_enabled_roots",
    "Identity",
    "assume_http2",
    "rustls_client_config",
];

fn tls_names_in(src: &str) -> Vec<&'static str> {
    let found = TLS_NAMES.iter().copied();
    found.filter(|name| src.contains(name)).collect()
}

#[test]
fn only_the_tls_module_installs_or_builds_a_provider() {
    for (path, src) in common::product_sources() {
        let found = tls_names_in(&src);
        assert!(found.is_empty() || path == TLS, "{path} uses {found:?}");
    }
}

#[test]
fn the_tls_check_sees_each_way_to_change_a_client() {
    for line in [
        "provider.map(CryptoProvider::install_default)",
        "builder.use_preconfigured_tls(config)",
        "builder.tls_backend_preconfigured(config)",
        "builder.tls_backend_native()",
        "builder.use_native_tls()",
        "builder.min_tls_version(v)",
        "builder.tls_version_max(v)",
        "builder.tls_sslkeylogfile(true)",
        "endpoint.use_key_log()",
        "builder.danger_accept_invalid_certs(true)",
        "builder.tls_danger_accept_invalid_hostnames(true)",
        "config.dangerous().set_certificate_verifier(v)",
        "builder.add_root_certificate(cert)",
        "builder.tls_certs_only(certs)",
        "provider.kx_groups.clear()",
        "tls.ca_certificate(cert)",
        "tls.trust_anchor(anchor)",
        "tls.with_native_roots()",
        "tls.with_enabled_roots()",
        "tls.identity(Identity::from_pem(cert, key))",
        "tls.assume_http2(true)",
        "tls.rustls_client_config(config)",
    ] {
        assert!(!tls_names_in(line).is_empty(), "{line}");
    }
    let plain = "reqwest::Client::builder().timeout(deadline).no_proxy().build()";
    assert!(tls_names_in(plain).is_empty());
}

const RPC: &str = "crates/bsc-settle/src/rpc.rs";
const API: &str = "crates/facilitator/src/api.rs";
const LIGHTWALLETD: &str = "crates/zcash-watch/src/lightwalletd.rs";

/// The merchant's proxy: its server, its client of the facilitator and that of the merchant's own
/// server.
const PROXY: &str = "crates/merchant/src/serve.rs";
const PROXY_FACILITATOR: &str = "crates/merchant/src/serve/facilitator.rs";
const PROXY_UPSTREAM: &str = "crates/merchant/src/serve/upstream.rs";

/// The only files that may name something that opens a connection or takes one, and each use they
/// make of it,
/// which appears once.
const NETWORK_USES: &[(&str, &[&str])] = &[
    (
        API,
        &[
            "use tokio::net::{TcpListener, TcpSocket};",
            "    socket: TcpSocket,",
            "    listener: TcpListener,",
            "if !address.ip().is_loopback() {
            return Err(ServerError::NotLoopback(address));
        }",
            "SocketAddr::V4(_) => TcpSocket::new_v4()?,",
            "SocketAddr::V6(_) => TcpSocket::new_v6()?,",
            "socket.bind(address)?;",
            "listener: self.socket.listen(MOST_QUEUED)?,",
            "use hyper_util::rt::{TokioIo, TokioTimer};",
            "use hyper_util::server::graceful::GracefulShutdown;",
            "use hyper_util::service::TowerToHyperService;",
        ],
    ),
    (
        LIGHTWALLETD,
        &[
            "use tonic::transport::{Channel, ClientTlsConfig, Endpoint};",
            "use tonic::Code;",
            "compact_tx_streamer_client::CompactTxStreamerClient,",
            "client: CompactTxStreamerClient<Channel>,",
            "client: CompactTxStreamerClient::new(endpoint.connect_lazy()),",
            "fn refused(status: tonic::Status)",
        ],
    ),
    (
        RPC,
        &[
            "use reqwest::Url;",
            "http: reqwest::Client,",
            "reqwest::Client::builder()",
            "http: reqwest::ClientBuilder,",
            "reqwest::redirect::Policy::none()",
            "error: &reqwest::Error)",
        ],
    ),
    (
        TLS,
        &[
            "use rustls::crypto::CryptoProvider;",
            "use rustls::NamedGroup;",
            "rustls::crypto::aws_lc_rs::default_provider()",
        ],
    ),
    (
        PROXY_FACILITATOR,
        &["use reqwest::{redirect, Client, Url};"],
    ),
    (
        PROXY,
        &[
            "use hyper_util::rt::{TokioIo, TokioTimer};",
            "use tokio::net::TcpListener;",
            "TcpListener::bind(proxy.config.listen)",
        ],
    ),
    (
        PROXY_UPSTREAM,
        &[
            "use hyper_util::rt::TokioIo;",
            "use tokio::net::TcpStream;",
            "TcpStream::connect(self.address)",
        ],
    ),
];

/// The direct dependencies of the crates, development ones aside. A new one is a new line here:
/// if it can open a connection, its name goes into `NETWORK_NAMES` too.
const DEPENDENCIES: &[&str] = &[
    "anyhow",
    "axum",
    "base64",
    "bsc_settle",
    "clap",
    "hex",
    "hmac",
    "http_body_util",
    "hyper",
    "hyper_util",
    "merchant_client",
    "pay_core",
    "prost",
    "rand",
    "reqwest",
    "rusqlite",
    "rustix",
    "rustls",
    "secp256k1",
    "serde",
    "serde_json",
    "sha2",
    "sha3",
    "thiserror",
    "tokio",
    "toml",
    "tonic",
    "tracing",
    "zcash_client_backend",
    "zcash_client_sqlite",
    "zcash_keys",
    "zcash_primitives",
    "zcash_protocol",
    "zcash_watch",
    "zeroize",
    "zip32",
];

/// The features of the dependencies whose features decide how a client connects, whom it trusts or
/// what reads a body;
/// `default` stands for the default ones.
const FEATURES: &[(&str, &[&str])] = &[
    // Without `json`, `form`, `query` and `multipart` it has no reader of bodies of its own.
    ("axum", &["http1", "tokio"]),
    ("hyper", &["client", "http1", "server"]),
    (
        "hyper_util",
        &["http1", "server-graceful", "service", "tokio"],
    ),
    ("reqwest", &["rustls-tls-webpki-roots-no-provider"]),
    ("rustix", &["default", "fs", "process"]),
    (
        "rustls",
        &["aws_lc_rs", "prefer-post-quantum", "std", "tls12"],
    ),
    ("tonic", &["tls-webpki-roots"]),
    ("tracing", &["std"]),
    (
        "zcash_client_backend",
        &[
            "default",
            "lightwalletd-tonic",
            "lightwalletd-tonic-tls-webpki-roots",
            "orchard",
        ],
    ),
];

/// Crates, types and functions that open or take a connection, do TLS or resolve a name.
const NETWORK_NAMES: &[&str] = &[
    "CompactTxStreamerClient",
    "TcpListener",
    "TcpSocket",
    "TcpStream",
    "UdpSocket",
    "UnixDatagram",
    "UnixListener",
    "UnixSocket",
    "UnixStream",
    "hyper_util",
    "lookup_host",
    "reqwest",
    "rustls",
    "to_socket_addrs",
    "tonic",
];

/// How the source names the type that starts another program, which could connect in its place.
const PROGRAMS: &[&str] = &["process::Command", "process::{", "process::*"];

/// The API only takes connections. Its socket is listed, and this call on it would open one. The files
/// of its modules, which reach the socket too, are in the directory `api`.
const OPENS: &str = "connect(";
const API_FILES: &str = "crates/facilitator/src/api";

/// The names in `src` that reach the network, the uses `NETWORK_USES` gives `path` aside.
fn network_names_in(path: &str, src: &str) -> Vec<String> {
    let mut rest = src.to_owned();
    let uses = NETWORK_USES.iter().find(|(file, _)| *file == path);
    for text in uses.into_iter().flat_map(|(_, texts)| *texts) {
        rest = rest.replacen(text, "", 1);
    }
    let words = rest.split(|c: char| !c.is_alphanumeric() && c != '_');
    let network = words.filter(|w| NETWORK_NAMES.contains(w));
    let programs = PROGRAMS.iter().copied().filter(|p| src.contains(p));
    let is_opened = path.starts_with(API_FILES) && src.contains(OPENS);
    let opens = is_opened.then_some(OPENS);
    let found = network.chain(programs).chain(opens);
    found.map(str::to_owned).collect()
}

#[test]
fn only_the_listed_files_reach_the_network() {
    let sources = common::product_sources();
    for (path, src) in &sources {
        let found = network_names_in(path, src);
        assert!(found.is_empty(), "{path} reaches the network: {found:?}");
    }
    for (file, uses) in NETWORK_USES {
        let (_, src) = sources.iter().find(|(path, _)| path == file).unwrap();
        for text in *uses {
            assert_eq!(src.matches(text).count(), 1, "{file}: `{text}`");
        }
    }
}

#[test]
fn the_network_check_refuses_a_client_that_is_not_listed() {
    let elsewhere = "crates/facilitator/src/client.rs";
    for src in [
        "reqwest::Client::new()",
        "use reqwest as http;",
        "use reqwest::Url;",
        "rustls::ClientConfig::builder()",
        "tonic::transport::ClientTlsConfig::new()",
        "CompactTxStreamerClient::connect(url)",
        "std::net::TcpStream::connect(address)",
        "hyper_util::client::legacy::connect::HttpConnector::new()",
        "use tokio::net::{TcpListener, TcpStream};",
        "TcpSocket::new_v4()",
        "UdpSocket::bind(address)",
        "UnixDatagram::unbound()",
        "UnixListener::bind(path)",
        "tokio::net::TcpListener::bind(address)",
        "UnixSocket::new_stream()",
        "UnixStream::connect(path)",
        "tokio::net::lookup_host(name)",
        "name.to_socket_addrs()",
        "std::process::Command::new(name)",
        "use tokio::process::{Child, Command};",
        "use std::process::*;",
    ] {
        assert!(!network_names_in(elsewhere, src).is_empty(), "{src}");
    }
    for src in [
        "use std::net::SocketAddr;",
        "tonics",
        "use std::process::ExitCode;",
        "Command::Check { key }",
    ] {
        assert!(network_names_in(elsewhere, src).is_empty(), "{src}");
    }
    // A listed file has its listed uses only, each of them once.
    let one = "reqwest::Client::builder()";
    assert!(network_names_in(RPC, one).is_empty());
    assert_eq!(network_names_in(RPC, &one.repeat(2)), ["reqwest"]);
    assert_eq!(network_names_in(RPC, "reqwest::get(url)"), ["reqwest"]);
    assert_eq!(network_names_in(TLS, one), ["reqwest"]);

    // The socket of the API is listed, and could open a connection too.
    let sources = common::product_sources();
    let (_, api) = sources.iter().find(|(path, _)| path == API).unwrap();
    assert!(network_names_in(API, api).is_empty());
    let opens = "self.socket.connect(address)";
    assert_eq!(
        network_names_in(API, &format!("{api}{opens}")),
        ["connect("]
    );
    let within = "crates/facilitator/src/api/verify.rs";
    assert_eq!(network_names_in(within, opens), ["connect("]);
}

/// How the source of a server names a body that something else than `merchant_client::api::read` has
/// read: the extractors of axum and of axum-extra, and the readers of serde_json.
const BODY_READERS: &[&str] = &[
    "Json",
    "JsonDeserializer",
    "JsonLines",
    "Form",
    "RawForm",
    "Query",
    "Multipart",
    "Protobuf",
    "Cbor",
    "Msgpack",
    "axum_extra",
    "from_slice",
    "from_str",
    "from_reader",
    "Deserialize",
    "DeserializeOwned",
    "Deserializer",
    "StreamDeserializer",
];

fn body_readers_in(src: &str) -> Vec<&str> {
    let words = src.split(|c: char| !c.is_alphanumeric() && c != '_');
    words.filter(|w| BODY_READERS.contains(w)).collect()
}

#[test]
fn a_body_of_the_api_has_one_reader() {
    let mut reads = 0;
    for (path, src) in common::product_sources() {
        if path.starts_with("crates/facilitator/src/api") {
            let found = body_readers_in(&src);
            assert!(found.is_empty(), "{path} reads a body with {found:?}");
            reads += src.matches("api::read(").count();
        } else if path.starts_with("crates/facilitator/") {
            assert!(!src.contains("axum"), "{path}: the server is {API}");
        }
    }
    // One for each call that has a body.
    assert_eq!(reads, 3);

    for src in [
        "async fn invoices(Json(body): Json<InvoiceRequest>)",
        "use axum::{Json, Router};",
        "axum::Json::from_bytes(&body)",
        "body: axum::extract::Json<Value>",
        "Form(body): Form<InvoiceRequest>",
        "serde_json::from_slice(&body)",
        "serde_json::from_str::<InvoiceRequest>(text)",
        "InvoiceRequest::deserialize(&mut serde_json::Deserializer::from_reader(body))",
    ] {
        assert!(!body_readers_in(src).is_empty(), "{src}");
    }
    let own = "let asked: InvoiceRequest = api::read(body).map_err(|_| Refusal::Body)?;";
    assert!(body_readers_in(own).is_empty());
}

/// How a transaction, or what authorizes one, is put together from parts. The tests of the watcher
/// make transactions this way, without a proof or a signature: valid on no network. Nothing that
/// ships makes one.
const TRANSACTION_PARTS: &[&str] = &[
    "from_parts_v6",
    "Authorized::from_parts",
    "Proof::new",
    "map_authorization",
];

#[test]
fn nothing_that_ships_puts_a_transaction_together() {
    for (path, src) in common::product_sources() {
        for name in TRANSACTION_PARTS {
            assert!(!src.contains(name), "{path}: `{name}`");
        }
    }
    // The names are the ones the tests use.
    let tests = common::read("crates/zcash-watch/tests/support/mod.rs");
    for name in TRANSACTION_PARTS {
        assert!(tests.contains(name), "{name}");
    }
}

/// The dependencies of a manifest that ship, and their features in the form of `FEATURES`.
fn shipped_dependencies(manifest: &str) -> Vec<(String, Vec<String>)> {
    let mut table: toml::Table = manifest.parse().unwrap();
    table.remove("dev-dependencies");
    let mut out = Vec::new();
    for (name, spec) in common::dependencies(&table.to_string()) {
        let listed = spec.get("features").and_then(toml::Value::as_array);
        let features = listed.into_iter().flatten().filter_map(|f| f.as_str());
        let mut features: Vec<_> = features.map(str::to_owned).collect();
        let default = ["default-features", "default_features"]
            .iter()
            .find_map(|key| spec.get(key).and_then(toml::Value::as_bool));
        // Left out, it means yes, except in a member that takes the workspace's entry: that one
        // decides then, and it is read as well.
        if default.unwrap_or(spec.get("workspace").is_none()) {
            features.push("default".to_owned());
        }
        out.push((name.replace('-', "_"), features));
    }
    // `dependency/feature` in the crate's own features.
    let own = table.get("features").and_then(toml::Value::as_table);
    for turned_on in own.into_iter().flat_map(toml::Table::values) {
        for entry in turned_on.as_array().into_iter().flatten() {
            if let Some((name, feature)) = entry.as_str().unwrap().split_once('/') {
                let name = name.trim_end_matches('?').replace('-', "_");
                out.push((name, vec![feature.to_owned()]));
            }
        }
    }
    out
}

#[test]
fn the_shipped_dependencies_are_the_listed_ones() {
    use std::collections::BTreeSet;

    let root = shipped_dependencies(&common::read("Cargo.toml"));
    let mut members = Vec::new();
    for path in common::files(&common::root().join("crates"), &|n| n == "Cargo.toml") {
        members.extend(shipped_dependencies(
            &std::fs::read_to_string(path).unwrap(),
        ));
    }
    let names: BTreeSet<_> = members.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names, DEPENDENCIES.iter().copied().collect());
    for (name, expected) in FEATURES {
        let of_it = root.iter().chain(&members).filter(|(n, _)| n == name);
        let on: BTreeSet<_> = of_it.flat_map(|(_, f)| f).map(String::as_str).collect();
        assert_eq!(on, expected.iter().copied().collect(), "features of {name}");
    }
}

/// The service holds viewing keys only: what makes a spending key is in the operator's tool.
#[test]
fn only_the_operators_tool_can_make_a_spending_key() {
    let mut in_the_tool = std::collections::BTreeSet::new();
    for (path, source) in common::product_sources() {
        for name in ["SpendingKey", "from_seed", "zip32"] {
            if !source.contains(name) {
                continue;
            }
            assert!(path.starts_with("crates/bootstrap/"), "{path} names {name}");
            in_the_tool.insert(name);
        }
    }
    assert_eq!(in_the_tool.len(), 3, "the names are those the code uses");
    // No crate that ships takes the tool in.
    for dir in std::fs::read_dir(common::root().join("crates")).unwrap() {
        let manifest = std::fs::read_to_string(dir.unwrap().path().join("Cargo.toml"));
        let Ok(manifest) = manifest else { continue };
        let names = shipped_dependencies(&manifest);
        assert!(names.iter().all(|(name, _)| name != "bootstrap"));
    }
}

#[test]
fn the_dependency_check_reads_every_way_to_turn_a_feature_on() {
    for (manifest, features) in [
        ("[dependencies]\na-b = \"1\"", vec!["default"]),
        (
            "[dependencies.a-b]\nversion = \"1\"\ndefault-features = false\nfeatures = [\"x\"]",
            vec!["x"],
        ),
        ("[dependencies]\na-b = { workspace = true }", vec![]),
        (
            "[dependencies]\na-b = { workspace = true, default-features = true }",
            vec!["default"],
        ),
        (
            "[dependencies]\na-b = { workspace = true, default_features = true }",
            vec!["default"],
        ),
        ("[build-dependencies]\na-b.workspace = true", vec![]),
        ("[features]\ny = [\"a-b?/x\"]", vec!["x"]),
        (
            "[target.'cfg(unix)'.dependencies]\na-b = \"1\"",
            vec!["default"],
        ),
    ] {
        let features = features.into_iter().map(str::to_owned).collect();
        let expected = [("a_b".to_owned(), features)];
        assert_eq!(shipped_dependencies(manifest), expected, "{manifest}");
    }
    assert!(shipped_dependencies("[dev-dependencies]\na = \"1\"").is_empty());
}

/// How the one HTTP client is built, comments aside: provider check, address check, deadline, no
/// redirect, no proxy, and nothing else.
const CLIENT: &str = "    ) -> Result<Self, RpcError> {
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
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()
            .map_err(|_| RpcError::Client)?;
        Ok(Self { http, url })
    }
";

/// How often the source of the client has each text that makes the client, opens it to other code or
/// changes a request.
const CLIENT_TEXTS: &[(&str, usize)] = &[
    (CLIENT, 1),
    (
        "Self::build(reqwest::Client::builder(), url, deadline)\n",
        1,
    ),
    ("{\n    http: reqwest::Client,\n    url: Url,\n}", 1),
    (".post(self.url.clone())\n", 1),
    ("::build(", 1),
    ("RpcClient {", 3),
    ("Self {", 1),
    ("Default", 0),
    ("::default", 0),
    (".http", 1),
    (".url", 1),
    (".timeout(", 1),
    ("mod ", 0),
];

/// The texts that `src` has more or less often than the reviewed client.
fn changed_in_client(src: &str) -> Vec<&'static str> {
    let changed = |(text, times): &&(&str, usize)| src.matches(text).count() != *times;
    let texts = CLIENT_TEXTS.iter().filter(changed);
    texts.map(|(text, _)| *text).collect()
}

#[test]
fn the_http_client_has_the_reviewed_settings() {
    let sources = common::product_sources();
    let (_, src) = sources.iter().find(|(path, _)| path == RPC).unwrap();
    let changed = changed_in_client(src);
    assert!(changed.is_empty(), "{RPC} changed at: {changed:#?}");

    // Each text finds a change that no other one finds.
    let [client, new, fields, post, ..] = CLIENT_TEXTS else {
        unreachable!()
    };
    for (from, to, found) in [
        (".no_proxy()", "", client.0),
        ("url, deadline)\n", "url, deadline).map(f)\n", new.0),
        (
            "    http: reqwest::Client,",
            "    pub http: reqwest::Client,",
            fields.0,
        ),
        ("self.url.clone()", "self.url.clone().join(p)", post.0),
    ] {
        assert!(src.contains(from), "{from}");
        assert_eq!(changed_in_client(&src.replacen(from, to, 1)), [found]);
    }
    for (added, found) in [
        ("Self::build(b, url, LONG)", "::build("),
        ("RpcClient { ..b }", "RpcClient {"),
        ("Self { ..b }", "Self {"),
        ("#[derive(Default)]", "Default"),
        ("<_>::default()", "::default"),
        ("self.http.get(b)", ".http"),
        ("self.url = b", ".url"),
        ("request.timeout(LONG)", ".timeout("),
        ("mod node;", "mod "),
    ] {
        assert_eq!(changed_in_client(&format!("{src}\n{added}")), [found]);
    }
}

/// The builder of the proxy's client of the facilitator, as reviewed: a deadline, no redirect and
/// no proxy. The address it takes is checked above it.
const PROXY_CLIENT: &str = "Client::builder()
            .timeout(deadline)
            .redirect(redirect::Policy::none())
            .no_proxy()
            .build()";

#[test]
fn the_proxy_client_of_the_facilitator_has_the_reviewed_settings() {
    let sources = common::product_sources();
    let (_, src) = sources
        .iter()
        .find(|(path, _)| path == PROXY_FACILITATOR)
        .unwrap();
    assert_eq!(src.matches(PROXY_CLIENT).count(), 1);
    // No other client is made.
    assert_eq!(src.matches("Client::").count(), 1);
    assert_eq!(src.matches("https_or_loopback_http(").count(), 1);
}

/// How often the source of the lightwalletd client has each text that decides whom it trusts, which
/// address it takes and who can build it.
const WATCH_TEXTS: &[(&str, usize)] = &[
    (
        "    fn trust() -> ClientTlsConfig {\n        ClientTlsConfig::new().with_webpki_roots()\n    }\n",
        1,
    ),
    ("Self::build(url, deadline, Self::trust())\n", 1),
    (
        "let host = url.strip_prefix(\"https://\").unwrap_or_default();\n        if host.is_empty() || host.contains(['@', ' ', '?', '#']) {\n            return Err(SourceError::Url);",
        1,
    ),
    ("pay_core::tls::check_installed()?;\n        let host", 1),
    (
        "Endpoint::from_shared(url.to_owned())\n            .map_err(|_| SourceError::Url)?\n            .tls_config(tls)\n            .map_err(|_| SourceError::Url)?;\n",
        1,
    ),
    ("ClientTlsConfig", 4),
    ("::build(", 1),
    ("::trust(", 1),
    ("fn build(", 1),
    ("Endpoint::", 1),
    ("Channel::", 0),
    ("tls_config", 1),
    ("Lightwalletd {", 5),
    ("Self {", 1),
    ("Default", 0),
    ("::default", 2),
    (".client", 5),
    ("tokio::time::timeout(self.deadline, ", 1),
    ("mod ", 0),
    ("pub struct Lightwalletd {\n    client: CompactTxStreamerClient<Channel>,\n    deadline: Duration,\n}\n", 1),
    ("    fn build(url: &str, deadline: Duration, tls: ClientTlsConfig) -> Result<Self, SourceError> {\n        pay_core::tls::check_installed()?;\n        let host = url.strip_prefix(\"https://\").unwrap_or_default();\n        if host.is_empty() || host.contains(['@', ' ', '?', '#']) {\n            return Err(SourceError::Url);\n        }\n        let endpoint = Endpoint::from_shared(url.to_owned())\n            .map_err(|_| SourceError::Url)?\n            .tls_config(tls)\n            .map_err(|_| SourceError::Url)?;\n        let named = endpoint.uri().authority().ok_or(SourceError::Url)?;\n        let after = named.as_str().strip_prefix(named.host());\n        let port = named.port().map(|port| format!(\":{port}\"));\n        if after != Some(port.as_deref().unwrap_or_default()) {\n            return Err(SourceError::Url);\n        }\n        Ok(Self {\n            client: CompactTxStreamerClient::new(endpoint.connect_lazy()),\n            deadline,\n        })\n    }\n", 1),
    ("    async fn within<T>(\n        &self,\n        question: impl Future<Output = Result<T, SourceError>>,\n    ) -> Result<T, SourceError> {\n        match tokio::time::timeout(self.deadline, question).await {\n            Ok(answer) => answer,\n            Err(_) => Err(SourceError::Deadline),\n        }\n    }\n", 1),
    ("fn refused(status: tonic::Status) -> SourceError {\n    match status.code() {\n        Code::DeadlineExceeded => SourceError::Deadline,\n        _ => SourceError::Unavailable,\n    }\n}\n", 1),
    ("self.within(self.ask_tip()).await", 1),
    ("self.within(self.ask_state(height)).await", 1),
    ("self.within(self.ask_blocks(", 2),
    ("if kept.len() >= most {\n                return Err(SourceError::TooMuch);", 1),
    ("if bytes > MAX_BYTES {\n                return Err(SourceError::TooMuch);", 1),
    (
        "    pub fn new(url: &str, deadline: Duration) -> Result<Self, SourceError> {\n        Self::build(url, deadline, Self::trust())\n    }\n",
        1,
    ),
    ("pub ", 3),
    ("deadline", 8),
    ("self.within(", 7),
    ("timeout", 1),
    ("status", 6),
    ("origin", 0),
    ("domain_name", 0),
    ("max_decoding", 1),
    ("let mut client = client.max_decoding_message_size(MAX_BLOCK_MESSAGE);\n", 1),
    ("const MAX_BLOCK_MESSAGE: usize = 1024 * 1024;\n", 1),
    ("const MAX_BLOCK_TRANSACTIONS: usize = 27_000;\n", 1),
    ("if block.vtx.len() > MAX_BLOCK_TRANSACTIONS {\n                return Err(SourceError::Answer(\"transactions of a block\"));", 1),
    ("print", 0),
];

/// The texts that `src` has more or less often than the reviewed lightwalletd client.
fn changed_in_watch(src: &str) -> Vec<&'static str> {
    let changed = |(text, times): &&(&str, usize)| src.matches(text).count() != *times;
    let texts = WATCH_TEXTS.iter().filter(changed);
    texts.map(|(text, _)| *text).collect()
}

#[test]
fn the_lightwalletd_client_has_the_reviewed_settings() {
    let sources = common::product_sources();
    let (_, src) = sources
        .iter()
        .find(|(path, _)| path == LIGHTWALLETD)
        .unwrap();
    let changed = changed_in_watch(src);
    assert!(
        changed.is_empty(),
        "{LIGHTWALLETD} changed at: {changed:#?}"
    );

    let [trust, new, address, provider, endpoint, ..] = WATCH_TEXTS else {
        unreachable!()
    };
    for (from, to, found) in [
        (".with_webpki_roots()", "", trust.0),
        ("Self::trust())\n", "Self::trust()).map(f)\n", new.0),
        ("'@', ", "", address.0),
        ("check_installed()?;", "check_installed();", provider.0),
        (
            ".tls_config(tls)\n",
            ".tls_config(tls)\n.origin(o)\n",
            endpoint.0,
        ),
    ] {
        assert!(src.contains(from), "{from}");
        assert!(
            changed_in_watch(&src.replacen(from, to, 1)).contains(&found),
            "{to}"
        );
    }
    for (added, found) in [
        ("fn other(tls: ClientTlsConfig)", "ClientTlsConfig"),
        ("Self::build(url, LONG, t)", "::build("),
        ("Self::trust()", "::trust("),
        ("Endpoint::from_static(URL)", "Endpoint::"),
        ("Channel::from_static(URL)", "Channel::"),
        ("endpoint.tls_config_with(t)", "tls_config"),
        ("Lightwalletd { ..b }", "Lightwalletd {"),
        ("Self { ..b }", "Self {"),
        ("#[derive(Default)]", "Default"),
        ("<_>::default()", "::default"),
        ("self.client = b", ".client"),
        ("mod node;", "mod "),
    ] {
        assert!(
            changed_in_watch(&format!("{src}\n{added}")).contains(&found),
            "{added}"
        );
    }
    // Edits that leave every name in place and change what the client does.
    for (from, to) in [
        ("    client: Compact", "    pub client: Compact"),
        (
            "    deadline: Duration,\n}",
            "    pub deadline: Duration,\n}",
        ),
        ("    fn build(", "    pub fn build("),
        (
            "        Self::build(url, deadline, Self::trust())",
            "        let url = OTHER;\n        Self::build(url, deadline, Self::trust())",
        ),
        (
            "            deadline,\n",
            "            deadline: deadline * 9,\n",
        ),
        (
            "let endpoint = Endpoint::from_shared(url.to_owned())",
            "let endpoint = Endpoint::from_shared(url.replacen('s', \"\", 1))",
        ),
        (".connect_lazy()", ".origin(o).connect_lazy()"),
        (".connect_lazy()", ".tls_config(t)?.connect_lazy()"),
        (
            "CompactTxStreamerClient::new(endpoint.connect_lazy())",
            "CompactTxStreamerClient::new(endpoint.connect_lazy()).max_decoding_message_size(M)",
        ),
        (
            "timeout(self.deadline, question)",
            "timeout(self.deadline * 9, question)",
        ),
        (
            "timeout(self.deadline, question).await",
            "Ok(question.await)",
        ),
        ("self.within(self.ask_tip()).await", "self.ask_tip().await"),
        ("        self.within(async {", "        (async {"),
        (
            "self.within(self.ask_state(height)).await",
            "self.ask_state(height).await",
        ),
        ("self.within(self.ask_blocks(", "(self.ask_blocks("),
        (
            "if after != Some(port.as_deref().unwrap_or_default()) {",
            "if false {",
        ),
        ("if kept.len() >= most {", "if false {"),
        ("if bytes > MAX_BYTES {", "if false {"),
        (
            "if block.vtx.len() > MAX_BLOCK_TRANSACTIONS {",
            "if false {",
        ),
        ("(MAX_BLOCK_MESSAGE)", "(usize::MAX)"),
        (
            "MAX_BLOCK_MESSAGE: usize = 1024",
            "MAX_BLOCK_MESSAGE: usize = 4096",
        ),
        ("= 27_000;", "= usize::MAX;"),
        (
            "_ => SourceError::Unavailable",
            "_ => SourceError::Answer(leak(status.message()))",
        ),
        (
            "fn refused(status: tonic::Status) -> SourceError {\n",
            "fn refused(status: tonic::Status) -> SourceError {\n    eprintln!(\"{status}\");\n",
        ),
    ] {
        assert!(src.contains(from), "{from}");
        assert!(
            !changed_in_watch(&src.replacen(from, to, 1)).is_empty(),
            "{to}"
        );
    }
    let setter = "impl Lightwalletd { fn set(&mut self, d: Duration) { self.deadline = d } }";
    assert!(!changed_in_watch(&format!("{src}\n{setter}")).is_empty());
}

/// The scans read files and names as they are written, so no crate gives a dependency another name,
/// and none names a file to take code from.
#[test]
fn shipped_code_lies_where_the_scans_read_it() {
    for (path, src) in common::product_sources() {
        assert!(!takes_a_file(&src), "{path} takes code from a named file");
    }
    let crates = common::files(&common::root().join("crates"), &|n| n == "Cargo.toml");
    for path in crates
        .into_iter()
        .chain([common::root().join("Cargo.toml")])
    {
        let name = common::rel(&path);
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(moved_or_renamed(&text), None, "{name}");
    }
    for yes in [
        "include!(\"a.inc\");",
        "#[path = \"../tests/a.rs\"]\nmod a;",
        "#[cfg_attr(\n    unix,\n    path = \"a.rs\"\n)]\nmod a;",
    ] {
        assert!(takes_a_file(yes), "{yes}");
    }
    for no in [
        "include_str!(\"a.json\")",
        "info!(id = 1, path = %p)",
        "#[cfg_attr(unix, derive(Debug))]\nstruct A;\nlet path = 1;",
    ] {
        assert!(!takes_a_file(no), "{no}");
    }
    for yes in [
        "[dependencies]\nhttp = { package = \"reqwest\", version = \"0.12\" }",
        "[[bin]]\nname = \"a\"\npath = \"tests/a.rs\"",
        "[lib]\npath = \"lib.txt\"",
        "[lib]\npath = \"src/lib.txt\"",
        "[lib]\npath = \"src/../tests/lib.rs\"",
        "[lib]\npath = \"src/.a/lib.rs\"",
        "[[example]]\nname = \"a\"\npath = \"tests/a.rs\"",
        "[package]\nbuild = \"tests/build.rs\"",
    ] {
        assert!(moved_or_renamed(yes).is_some(), "{yes}");
    }
    let plain = "[package]\nbuild = false\n[lib]\npath = \"src/lib.rs\"\n[dependencies]\na = { path = \"../a\" }";
    assert_eq!(moved_or_renamed(plain), None);
}

fn takes_a_file(src: &str) -> bool {
    let conditional = |rest: &str| rest.split(")]").next().unwrap().contains("path =");
    src.contains("include!")
        || src.contains("#[path")
        || src.split("#[cfg_attr(").skip(1).any(conditional)
}

/// The dependency a manifest renames, or the target whose source it takes from outside `src`.
fn moved_or_renamed(manifest: &str) -> Option<String> {
    let mut dependencies = common::dependencies(manifest).into_iter();
    if let Some((name, _)) = dependencies.find(|(_, spec)| spec.get("package").is_some()) {
        return Some(name);
    }
    let table: toml::Table = manifest.parse().unwrap();
    let build = table.get("package").and_then(|p| p.get("build"));
    if build.is_some_and(|b| b.as_bool() != Some(false) && b.as_str() != Some("build.rs")) {
        return Some("build".to_owned());
    }
    let outside = |target: &toml::Value| {
        let path = target.get("path").and_then(toml::Value::as_str);
        path.is_some_and(|p| !p.starts_with("src/") || !p.ends_with(".rs") || p.contains("/."))
    };
    let targets = ["lib", "bin", "example"].into_iter();
    let moved = |target: &&str| match table.get(*target) {
        Some(toml::Value::Array(all)) => all.iter().any(outside),
        Some(one) => outside(one),
        None => false,
    };
    targets.filter(moved).map(str::to_owned).next()
}

/// The way `src` reads an environment variable, if it does. Program arguments, and what cargo sets
/// at build time, are not the environment.
fn environment_read(src: &str) -> Option<&'static str> {
    let fixed = [
        "env::var",
        "env::*",
        "env::set_var",
        "env::{self as ",
        "var_os(",
        "option_env!",
        "dotenv",
        "from_env(",
        "from_env::",
        "from_env_lossy(",
        "default_env(",
        "envy::",
        "Environment::default(",
        "Environment::with_",
        "/environ\"",
        "home_dir",
        "temp_dir",
    ];
    if let Some(found) = fixed.into_iter().find(|p| src.contains(p)) {
        return Some(found);
    }
    let renamed = |before: &str| before.trim_end().ends_with([':', '{', ',']);
    if src
        .match_indices("env as ")
        .any(|(at, _)| renamed(&src[..at]))
    {
        return Some("env as");
    }
    let group = |rest: &str| {
        let names = rest.split(';').next().unwrap();
        let mut words = names.split(|c: char| !c.is_alphanumeric() && c != '_');
        words.any(|w| ["var", "vars", "var_os", "vars_os"].contains(&w))
    };
    if src.split("env::{").skip(1).any(group) {
        return Some("env::{var}");
    }
    let of_cargo = |rest: &str| rest.starts_with("\"CARGO_") || rest.starts_with("\"OUT_DIR\"");
    let compiled_in = src.split("env!(").skip(1).any(|rest| !of_cargo(rest));
    compiled_in.then_some("env!(")
}

/// Whether a manifest turns on a feature called `env`. For any crate, because a member may take
/// clap under another name.
fn env_feature(manifest: &str) -> bool {
    let of_dependency = common::dependencies(manifest).iter().any(|(_, spec)| {
        let features = spec.get("features").and_then(|f| f.as_array());
        features.is_some_and(|f| f.iter().any(|x| x.as_str() == Some("env")))
    });
    let table: toml::Table = manifest.parse().unwrap();
    let features = table.get("features").map(ToString::to_string);
    of_dependency || features.is_some_and(|f| f.contains("/env\""))
}

/// Secrets enter as files (`pay_core::secrets`), so no shipped code reads the environment.
#[test]
fn no_code_reads_the_environment() {
    for (path, src) in common::product_sources() {
        assert_eq!(environment_read(&src), None, "{path}");
    }
    for manifest in common::files(&common::root(), &|n| n == "Cargo.toml") {
        let text = std::fs::read_to_string(&manifest).unwrap();
        let name = common::rel(&manifest);
        assert!(!env_feature(&text), "{name}: an `env` feature is on");
    }
}

#[test]
fn the_environment_search_leaves_other_code_alone() {
    for yes in [
        "std::env::var(\"K\")",
        "use std::env::{self, var};",
        "use std::env as e;",
        "use std::{fs, env as e};",
        "use std::{\n    env as e,\n};",
        "use std::env::{self as e};",
        "use std::env::{consts::{ARCH}, var};",
        "use std::env::*;",
        "std::env::set_var(k, v)",
        "var_os(k)",
        "option_env!(\"KEY\")",
        "dotenv::dotenv()",
        "EnvFilter::from_env(k)",
        "EnvFilter::builder().try_from_env()",
        "EnvFilter::builder().from_env_lossy()",
        "envy::from_env::<Config>()",
        "envy::prefixed(k)",
        "Environment::with_prefix(k)",
        "env!(\"KEY\")",
        "EnvFilter::from_default_env()",
        "\"/proc/self/environ\"",
        "std::env::home_dir()",
        "found.unwrap_or_else(std::env::temp_dir)",
    ] {
        assert!(environment_read(yes).is_some(), "{yes}");
    }
    for no in [
        "std::env::args()",
        "use std::{env, fs};",
        "use std::env::{args, consts};",
        "env!(\"CARGO_PKG_VERSION\")",
        "env!(\"OUT_DIR\")",
        "use crate::wire::{envelope, Header};",
        "format!(\"{envelope}\")",
        "use crate::my_env as e;",
        "Payment::try_from_envelope(e)",
        "Environment::Test",
        "minijinja::Environment::new()",
        "// use the env as given",
        "use std::{env::{args}, marker::PhantomInvariant};",
        "route(\"/environment\")",
    ] {
        assert_eq!(environment_read(no), None, "{no}");
    }
    for yes in [
        "[dependencies]\ncli = { workspace = true, features = [\"env\"] }",
        "[features]\nx = [\"clap/env\"]",
        "[features]\nx = [\"clap?/env\"]",
    ] {
        assert!(env_feature(yes), "{yes}");
    }
    assert!(!env_feature(
        "[features]\nx = [\"tracing-subscriber/env-filter\"]"
    ));
}

/// A file that others may read or change holds no secret of the service, so one place reads one.
#[test]
fn only_an_incoming_viewing_key_is_read_from_a_shared_file() {
    let sources = common::product_sources().into_iter();
    let naming = sources.filter(|(_, src)| src.contains("load_shared"));
    let paths: Vec<_> = naming.map(|(path, _)| path).collect();
    let expected = [
        "crates/core/src/secrets.rs",
        "crates/zcash-watch/src/keys.rs",
    ];
    assert_eq!(paths, expected);
}

/// A crate without this table would escape `unsafe_code`, `unwrap_used` and the other lints.
#[test]
fn every_crate_takes_the_workspace_lints() {
    let crates = common::files(&common::root().join("crates"), &|n| n == "Cargo.toml");
    assert!(!crates.is_empty());
    for path in crates {
        let text = std::fs::read_to_string(&path).unwrap();
        let manifest: toml::Table = text.parse().unwrap();
        let lints = manifest.get("lints").and_then(|l| l.get("workspace"));
        let on = lints.and_then(toml::Value::as_bool) == Some(true);
        assert!(on, "{}: [lints] workspace = true", common::rel(&path));
    }
}

/// Whether `src` allows a lint that `[workspace.lints.clippy]` denies, or their whole group.
fn turns_a_lint_off(src: &str) -> bool {
    let manifest: toml::Table = common::read("Cargo.toml").parse().unwrap();
    let denied = manifest["workspace"]["lints"]["clippy"].as_table().unwrap();
    ["allow(", "expect(", "warn("].iter().any(|attribute| {
        src.split(attribute).skip(1).any(|rest| {
            let named = rest.split(')').next().unwrap().split(',').map(str::trim);
            named
                .filter_map(|l| l.strip_prefix("clippy::"))
                .any(|l| l == "restriction" || denied.contains_key(l))
        })
    })
}

/// `src` without the allows of a print that a command may have, since it prints for its user.
///
/// Such an allow is `#[allow(clippy::print_stdout)]` or `#[allow(clippy::print_stderr)]`, alone on its
/// line, in a `src/main.rs`. The next line that is neither empty nor a `//` comment starts with
/// `fn main(` or is a `{` and nothing else. Any other allow stays in the text.
fn without_the_prints_of_a_command(path: &str, src: &str) -> String {
    if !path.ends_with("/src/main.rs") {
        return src.to_owned();
    }
    let allows = [
        "#[allow(clippy::print_stdout)]",
        "#[allow(clippy::print_stderr)]",
    ];
    let lines: Vec<_> = src.lines().map(str::trim).collect();
    let is_accepted = |at: usize| {
        let mut code = lines[at + 1..]
            .iter()
            .filter(|line| !line.is_empty() && !line.starts_with("//"));
        allows.contains(&lines[at])
            && code
                .next()
                .is_some_and(|line| line.starts_with("fn main(") || *line == "{")
    };
    let kept: Vec<_> = (0..lines.len())
        .filter(|at| !is_accepted(*at))
        .map(|at| lines[at])
        .collect();
    kept.join("\n")
}

/// The lints themselves: the table is whole, every local package is one the test above reads, and
/// no shipped code turns one of them off.
#[test]
fn the_workspace_lints_cannot_be_left_out() {
    let workspace = &common::read("Cargo.toml").parse::<toml::Table>().unwrap()["workspace"];
    let expected: toml::Table = r#"
        rust = { unsafe_code = "forbid" }
        [clippy]
        unwrap_used = "deny"
        expect_used = "deny"
        panic = "deny"
        todo = "deny"
        unimplemented = "deny"
        dbg_macro = "deny"
        print_stdout = "deny"
        print_stderr = "deny"
    "#
    .parse()
    .unwrap();
    for (group, lints) in expected {
        for (lint, level) in lints.as_table().unwrap() {
            let set = workspace["lints"].get(&group).and_then(|g| g.get(lint));
            assert_eq!(set, Some(level), "{group}::{lint}");
        }
    }

    let manifests = common::files(&common::root().join("crates"), &|n| n == "Cargo.toml");
    let mut read: Vec<_> = manifests
        .iter()
        .map(|p| {
            let manifest: toml::Table = std::fs::read_to_string(p).unwrap().parse().unwrap();
            manifest["package"]["name"].as_str().unwrap().to_owned()
        })
        .collect();
    let mut locked: Vec<_> = common::local_packages(&common::read("Cargo.lock"))
        .into_iter()
        .map(|p| p.0)
        .collect();
    read.sort();
    locked.sort();
    assert_eq!(locked, read, "a local package lies outside crates/");

    for (path, src) in common::product_sources() {
        let src = without_the_prints_of_a_command(&path, &src);
        assert!(!turns_a_lint_off(&src), "{path} turns a workspace lint off");
    }

    for yes in [
        "#![allow(clippy::unwrap_used)]",
        "#[allow(dead_code,\n clippy::panic)]",
        "#[expect(clippy::todo)]",
        "#[allow(clippy::restriction)]",
    ] {
        assert!(turns_a_lint_off(yes), "{yes}");
    }
    for no in [
        "#[allow(clippy::too_many_arguments)]",
        "#[expect(clippy::result_large_err)]",
        "#![allow(clippy::all)]",
    ] {
        assert!(!turns_a_lint_off(no), "{no}");
    }

    let of = |path, next: &str| {
        let src = format!("// Why.\n#[allow(clippy::print_stderr)]\n{next}\n");
        turns_a_lint_off(&without_the_prints_of_a_command(path, &src))
    };
    let main = "crates/a/src/main.rs";
    for no in [
        "mod init;",
        "fn run() {",
        "fn main_loop() {",
        "pub mod a {",
        "use a::b;",
        "{ a() }",
        "#[path = \"a.rs\"]\nmod a;",
        "",
    ] {
        assert!(of(main, no), "{no}");
    }
    for yes in [
        "fn main() {",
        "fn main() -> ExitCode {",
        "\n// Why.\nfn main() {",
        "    {",
    ] {
        assert!(!of(main, yes), "{yes}");
        assert!(of("crates/a/src/api.rs", yes), "{yes}");
    }
    // One that is accepted says nothing of the next.
    assert!(of(
        main,
        "fn main() {}\n#[allow(clippy::print_stderr)]\nmod a;"
    ));
    assert!(of(main, "fn main() {}\n#![allow(clippy::print_stderr)]"));
    // Before `fn main`, only the two prints are accepted, and only on the item.
    for attr in ["#[allow(clippy::panic)]", "#![allow(clippy::print_stderr)]"] {
        let src = format!("{attr}\nfn main() {{}}\n");
        let off = turns_a_lint_off(&without_the_prints_of_a_command(main, &src));
        assert!(off, "{attr}");
    }

    // Only a line of its own starts a test module.
    let text = "let a = \"#[cfg(test)]\nmod tests {\";\nb();\n}\n";
    assert!(common::product_part(text).contains("b();"));
    let module = "#[cfg(test)]\n#[allow(clippy::unwrap_used)]\nmod tests {\n    a\n}\nfn b() {}";
    assert_eq!(common::product_part(module), "fn b() {}");
}

/// `cargo deny` and `cargo audit` read the advisory exceptions from two files.
#[test]
fn both_advisory_lists_hold_the_same_exceptions() {
    let ids = |file: &str| -> Vec<String> {
        let text = std::fs::read_to_string(common::root().join(file)).unwrap();
        let config: toml::Table = text.parse().unwrap();
        let ignore = config["advisories"]["ignore"].as_array().unwrap();
        let id = |e: &toml::Value| e.get("id").unwrap_or(e).as_str().unwrap().to_owned();
        ignore.iter().map(id).collect()
    };
    assert_eq!(ids("deny.toml"), ids(".cargo/audit.toml"));

    // Nothing else in audit.toml, such as a severity threshold, may hide an advisory.
    let text = std::fs::read_to_string(common::root().join(".cargo/audit.toml")).unwrap();
    let config: toml::Table = text.parse().unwrap();
    assert_eq!(config.len(), 1);
    assert_eq!(config["advisories"].as_table().unwrap().len(), 1);
}

#[test]
fn code_in_a_module_called_tests_or_target_is_read() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["target", "src/target", "src/tests"] {
        let path = dir.path().join(name);
        std::fs::create_dir_all(&path).unwrap();
        std::fs::write(path.join("x.rs"), "").unwrap();
    }
    std::fs::write(dir.path().join("Cargo.toml"), "").unwrap();
    let found = common::files(dir.path(), &|n| n.ends_with(".rs"));
    let found: Vec<_> = found
        .iter()
        .map(|p| p.strip_prefix(dir.path()).unwrap().to_str().unwrap())
        .collect();
    assert_eq!(found, ["src/target/x.rs", "src/tests/x.rs"]);
}
