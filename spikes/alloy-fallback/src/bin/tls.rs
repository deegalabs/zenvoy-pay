//! `tls <none|product|x25519> <url> [webpki|empty-roots|ca.pem] [strict]`: asks an RPC endpoint for its chain id through alloy, with the given
//! rustls provider installed as the process default, and optionally with a client whose roots the caller supplies.
//! `strict` also refuses plain http, redirects and proxies.
use alloy::{
    providers::{Provider, ProviderBuilder},
    transports::http::reqwest,
};
use rustls::crypto::{aws_lc_rs, CryptoProvider};

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    match args[1].as_str() {
        "none" => {}
        "product" => aws_lc_rs::default_provider().install_default().unwrap(),
        "x25519" => CryptoProvider {
            kx_groups: vec![aws_lc_rs::kx_group::X25519],
            ..aws_lc_rs::default_provider()
        }
        .install_default()
        .unwrap(),
        other => panic!("unknown provider {other}"),
    }
    let url: reqwest::Url = args[2].parse().unwrap();
    let roots: Option<Vec<reqwest::Certificate>> = match args.get(3).map(String::as_str) {
        None => None,
        Some("empty-roots") => Some(vec![]),
        Some("webpki") => Some(
            webpki_root_certs::TLS_SERVER_ROOT_CERTS
                .iter()
                .map(|der| reqwest::Certificate::from_der(der).unwrap())
                .collect(),
        ),
        Some(path) => Some(vec![reqwest::Certificate::from_pem(
            &std::fs::read(path).unwrap(),
        )
        .unwrap()]),
    };
    let result = match roots {
        None => {
            ProviderBuilder::new()
                .connect_http(url)
                .get_chain_id()
                .await
        }
        Some(roots) => {
            let mut client = reqwest::Client::builder().tls_certs_only(roots);
            if args.get(4).is_some_and(|a| a == "strict") {
                client = client
                    .https_only(true)
                    .redirect(reqwest::redirect::Policy::none())
                    .no_proxy();
            }
            let client = client.build().unwrap();
            ProviderBuilder::new()
                .connect_reqwest(client, url)
                .get_chain_id()
                .await
        }
    };
    match result {
        Ok(id) => println!("chain id {id}"),
        Err(e) => println!("ERR {e:?}"),
    }
}
