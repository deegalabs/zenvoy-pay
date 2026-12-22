//! Prints the TLS version and group that each `host:port` selects.
use std::{
    error::Error,
    net::{TcpStream, ToSocketAddrs},
    sync::Arc,
    time::Duration,
};

const TIMEOUT: Duration = Duration::from_secs(15);

fn main() {
    for addr in std::env::args().skip(1) {
        println!(
            "{addr} | {}",
            probe(&addr).unwrap_or_else(|e| format!("FAILED {e}"))
        );
    }
}

fn probe(addr: &str) -> Result<String, Box<dyn Error>> {
    let host = addr.split(':').next().unwrap_or_default().to_string();
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
    let config = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    let ip = addr.to_socket_addrs()?.next().ok_or("no address")?;
    let mut tcp = TcpStream::connect_timeout(&ip, TIMEOUT)?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    let mut tls = rustls::ClientConnection::new(Arc::new(config), host.try_into()?)?;
    while tls.is_handshaking() {
        tls.complete_io(&mut tcp)?;
    }
    let version = tls.protocol_version().ok_or("no version")?;
    let group = tls.negotiated_key_exchange_group().ok_or("no group")?;
    Ok(format!("{version:?} {:?}", group.name()))
}
