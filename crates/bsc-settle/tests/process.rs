//! What the adapter takes from its process. One test, because both parts are process-wide.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used, clippy::panic)]

mod node;

use bsc_settle::{BscSettlement, ConnectError, RpcError};
use node::{params, secret, Node, SETTLER_KEY};

#[tokio::test]
async fn it_needs_the_tls_provider_and_ignores_a_proxy() {
    let node = Node::start();
    let key = secret(SETTLER_KEY);
    let refused = BscSettlement::connect(&params(), &node.url(), &key).await;
    assert!(matches!(refused, Err(ConnectError::Rpc(RpcError::Tls(_)))));

    pay_core::tls::install_tls_provider().unwrap();
    for name in ["http_proxy", "HTTP_PROXY", "all_proxy", "ALL_PROXY"] {
        std::env::set_var(name, "http://127.0.0.1:1");
    }
    BscSettlement::connect(&params(), &node.url(), &key)
        .await
        .unwrap();
}
