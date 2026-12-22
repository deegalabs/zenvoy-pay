//! The process's TLS provider.
//!
//! Every outbound TLS client of this workspace takes the rustls process default. This module is
//! the one place that installs it: `aws-lc-rs`, whose key-exchange order starts with the hybrid
//! group X25519MLKEM768. A peer without that group still connects, with a classical group: the
//! hybrid group is offered, never required.

use rustls::crypto::CryptoProvider;
use rustls::NamedGroup;

/// Why the process does not have the provider this module installs.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TlsProviderError {
    #[error("another TLS provider was installed first")]
    AlreadyInstalled,
    #[error("no TLS provider is installed")]
    NotInstalled,
    #[error("the TLS provider does not offer the hybrid group X25519MLKEM768 first")]
    NoHybridFirst,
}

/// The provider used for every TLS connection.
pub fn product_provider() -> CryptoProvider {
    rustls::crypto::aws_lc_rs::default_provider()
}

/// Whether `provider` offers X25519MLKEM768 first, the group a client sends its key share for.
pub fn check_provider(provider: &CryptoProvider) -> Result<(), TlsProviderError> {
    match provider.kx_groups.first() {
        Some(g) if g.name() == NamedGroup::X25519MLKEM768 => Ok(()),
        _ => Err(TlsProviderError::NoHybridFirst),
    }
}

/// Installs the provider as the process default and checks what is installed. Call it once, as
/// the first statement of `main`.
pub fn install_tls_provider() -> Result<(), TlsProviderError> {
    let provider = product_provider();
    check_provider(&provider)?;
    provider
        .install_default()
        .map_err(|_| TlsProviderError::AlreadyInstalled)?;
    check_installed()
}

/// Whether the process default is a provider that offers the hybrid group first. A TLS client calls
/// this before it is built.
pub fn check_installed() -> Result<(), TlsProviderError> {
    match CryptoProvider::get_default() {
        Some(installed) => check_provider(installed),
        None => Err(TlsProviderError::NotInstalled),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::pki_types::{PrivateKeyDer, ServerName};
    use rustls::{ClientConfig, ClientConnection, RootCertStore, ServerConfig, ServerConnection};
    use std::sync::Arc;

    #[test]
    fn the_product_provider_offers_the_hybrid_group_first() {
        let provider = product_provider();
        assert_eq!(check_provider(&provider), Ok(()));
        assert!(provider
            .kx_groups
            .iter()
            .any(|g| g.name() == NamedGroup::X25519));
    }

    #[test]
    // rustls deprecates ring for its lack of post-quantum groups, which is why it is the example.
    #[allow(deprecated)]
    fn a_provider_without_the_hybrid_group_first_is_refused() {
        let ring = rustls::crypto::ring::default_provider();
        let mut removed = product_provider();
        removed
            .kx_groups
            .retain(|g| g.name() != NamedGroup::X25519MLKEM768);
        let mut moved = product_provider();
        moved.kx_groups.rotate_left(1);
        for p in [ring, removed, moved] {
            assert_eq!(check_provider(&p), Err(TlsProviderError::NoHybridFirst));
        }
    }

    #[test]
    fn a_second_install_is_an_error_and_the_default_stays_hybrid() {
        // The first call may lose to another test of this process; the second must fail.
        let _ = install_tls_provider();
        assert_eq!(
            install_tls_provider(),
            Err(TlsProviderError::AlreadyInstalled)
        );
        assert_eq!(
            check_provider(CryptoProvider::get_default().unwrap()),
            Ok(())
        );
    }

    /// Runs a handshake in memory between a client on the process default and a server on
    /// `server_provider`, and returns the group the server saw.
    fn negotiated(server_provider: CryptoProvider) -> NamedGroup {
        let _ = install_tls_provider();
        let key = rcgen::generate_simple_self_signed(["localhost".to_owned()]).unwrap();
        let mut roots = RootCertStore::empty();
        roots.add(key.cert.der().clone()).unwrap();
        let default = CryptoProvider::get_default().unwrap().clone();
        let client = ClientConfig::builder_with_provider(default)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let server = ServerConfig::builder_with_provider(Arc::new(server_provider))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![key.cert.der().clone()],
                PrivateKeyDer::Pkcs8(key.signing_key.serialize_der().into()),
            )
            .unwrap();
        let name = ServerName::try_from("localhost").unwrap();
        let mut client = ClientConnection::new(Arc::new(client), name).unwrap();
        let mut server = ServerConnection::new(Arc::new(server)).unwrap();
        while client.is_handshaking() || server.is_handshaking() {
            let mut wire = Vec::new();
            while client.wants_write() {
                client.write_tls(&mut wire).unwrap();
            }
            let mut read = wire.as_slice();
            while !read.is_empty() {
                server.read_tls(&mut read).unwrap();
                server.process_new_packets().unwrap();
            }
            let mut wire = Vec::new();
            while server.wants_write() {
                server.write_tls(&mut wire).unwrap();
            }
            let mut read = wire.as_slice();
            while !read.is_empty() {
                client.read_tls(&mut read).unwrap();
                client.process_new_packets().unwrap();
            }
        }
        server.negotiated_key_exchange_group().unwrap().name()
    }

    #[test]
    fn a_hybrid_peer_gets_the_hybrid_group_and_a_classical_peer_still_connects() {
        assert_eq!(negotiated(product_provider()), NamedGroup::X25519MLKEM768);
        let mut classical = product_provider();
        classical
            .kx_groups
            .retain(|g| g.name() == NamedGroup::X25519);
        assert_eq!(negotiated(classical), NamedGroup::X25519);
    }
}
