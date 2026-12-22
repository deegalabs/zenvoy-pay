//! In its own process: a provider without the hybrid group is the process default here.

use pay_core::tls::{check_installed, product_provider, TlsProviderError};
use rustls::NamedGroup;

#[test]
fn an_installed_provider_without_the_hybrid_group_is_refused() {
    let mut classical = product_provider();
    classical
        .kx_groups
        .retain(|g| g.name() != NamedGroup::X25519MLKEM768);
    classical.install_default().unwrap();
    assert_eq!(check_installed(), Err(TlsProviderError::NoHybridFirst));
}
