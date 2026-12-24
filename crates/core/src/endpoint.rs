//! Which addresses a secret, or what it authorizes, may be sent to: `https`, or plain `http` to
//! this machine. The one place that decides it.

use std::net::IpAddr;

/// The address `host` names, when it is a loopback one, as a URL writes it: an IPv6 address may
/// stand in brackets. A name is not an address, `localhost` included: what it resolves to is not
/// ours to say.
pub fn loopback_ip(host: &str) -> Option<IpAddr> {
    let inner = host.strip_prefix('[').and_then(|h| h.strip_suffix(']'));
    let ip: IpAddr = inner.unwrap_or(host).parse().ok()?;
    ip.is_loopback().then_some(ip)
}

/// Whether a URL with this scheme and host is `https`, or `http` to a loopback address.
pub fn https_or_loopback_http(scheme: &str, host: &str) -> bool {
    scheme == "https" || (scheme == "http" && loopback_ip(host).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_text_goes_to_a_loopback_address_only() {
        for host in ["127.0.0.1", "127.9.9.9", "[::1]", "::1"] {
            assert!(https_or_loopback_http("http", host), "{host}");
        }
        for host in [
            "localhost",
            "10.0.0.1",
            "0.0.0.0",
            "127.0.0.1.node.example",
            "[[::1]]",
            "[::1",
            "",
        ] {
            assert!(!https_or_loopback_http("http", host), "{host}");
        }
        assert!(https_or_loopback_http("https", "node.example"));
        assert!(!https_or_loopback_http("ftp", "127.0.0.1"));
    }
}
