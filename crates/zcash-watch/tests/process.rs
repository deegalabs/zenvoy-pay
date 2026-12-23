//! What the client takes from its process. One test, because the provider is process-wide.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

use std::time::Duration;

use pay_core::tls::TlsProviderError;
use zcash_watch::{Lightwalletd, SourceError};

#[tokio::test]
async fn it_needs_the_tls_provider_before_a_client_is_built() {
    let url = "https://lightwalletd.example:443";
    let refused = Lightwalletd::new(url, Duration::from_secs(1)).unwrap_err();
    assert_eq!(refused, SourceError::Tls(TlsProviderError::NotInstalled));

    pay_core::tls::install_tls_provider().unwrap();
    Lightwalletd::new(url, Duration::from_secs(1)).unwrap();
}
