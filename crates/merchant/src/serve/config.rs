//! The configuration of `serve`: what `init` writes, where to listen, and what each route costs.
//!
//! No error here quotes a value of the file: a key or a password may be pasted where a value
//! belongs.

use std::fs::OpenOptions;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use hyper::header::{HeaderName, HeaderValue};
use merchant_client::digest;
use pay_core::endpoint::{https_or_loopback_http, loopback_ip};
use pay_core::folders;
use rustix::fs::OFlags;
use serde::Deserialize;

/// All the zatoshi there can be.
const MAX_ZAT: u64 = 2_100_000_000_000_000;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    facilitator: String,
    key_id: String,
    upstream: String,
    key_file: PathBuf,
    listen: SocketAddr,
    allowed_hosts: Vec<String>,
    pay_page_origin: Option<String>,
    #[serde(default, rename = "route")]
    routes: Vec<RouteFile>,
    #[serde(default = "max_in_flight")]
    max_in_flight: u16,
    #[serde(default = "max_connections")]
    max_connections: u16,
    #[serde(default = "max_invoices_per_second")]
    max_invoices_per_second: u32,
    #[serde(default = "max_verifies_per_second")]
    max_verifies_per_second: u32,
    #[serde(default = "max_reads_per_second")]
    max_reads_per_second: u32,
    #[serde(default = "connection_timeout_ms")]
    connection_timeout_ms: u64,
    #[serde(default = "header_timeout_ms")]
    header_timeout_ms: u64,
    #[serde(default = "body_timeout_ms")]
    body_timeout_ms: u64,
    #[serde(default = "write_timeout_ms")]
    write_timeout_ms: u64,
    #[serde(default = "facilitator_timeout_ms")]
    facilitator_timeout_ms: u64,
    #[serde(default = "upstream_timeout_ms")]
    upstream_timeout_ms: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RouteFile {
    method: String,
    path: String,
    amount_zat: u64,
    body: BodyRule,
    max_body_bytes: Option<u32>,
    #[serde(default)]
    forward_headers: Vec<String>,
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
enum BodyRule {
    Bytes,
    NotPart,
}

fn max_in_flight() -> u16 {
    64
}
fn max_connections() -> u16 {
    512
}
fn max_invoices_per_second() -> u32 {
    10
}
fn max_verifies_per_second() -> u32 {
    20
}
fn max_reads_per_second() -> u32 {
    10
}
fn write_timeout_ms() -> u64 {
    60_000
}
fn connection_timeout_ms() -> u64 {
    60_000
}
fn header_timeout_ms() -> u64 {
    10_000
}
fn body_timeout_ms() -> u64 {
    10_000
}
fn facilitator_timeout_ms() -> u64 {
    10_000
}
fn upstream_timeout_ms() -> u64 {
    30_000
}
/// The body a route takes when it does not say: none on the methods that normally carry none.
fn body_limit(method: &str) -> u32 {
    match method {
        "GET" | "HEAD" | "OPTIONS" | "DELETE" => 0,
        _ => 1024 * 1024,
    }
}

pub struct Config {
    pub facilitator: String,
    pub key_id: String,
    pub upstream: String,
    pub key_file: PathBuf,
    pub listen: SocketAddr,
    /// Each in the one spelling `digest::host` gives.
    pub allowed_hosts: Vec<String>,
    /// The one origin whose page may read invoices here. Without it nothing answers such a page.
    pub pay_page_origin: Option<HeaderValue>,
    pub routes: Vec<Route>,
    pub max_in_flight: usize,
    pub max_connections: usize,
    pub max_invoices_per_second: u32,
    pub max_verifies_per_second: u32,
    pub max_reads_per_second: u32,
    pub connection_timeout: Duration,
    pub header_timeout: Duration,
    pub body_timeout: Duration,
    pub write_timeout: Duration,
    pub facilitator_timeout: Duration,
    pub upstream_timeout: Duration,
}

pub struct Route {
    pub method: String,
    pub path: String,
    pub amount_zat: u64,
    /// Whether the body that arrived is part of the request digest.
    pub body_in_digest: bool,
    pub max_body_bytes: usize,
    pub forward_headers: Vec<HeaderName>,
}

/// Reads and checks the file. The two addresses are checked by the clients that use them.
pub fn load(path: &Path) -> Result<Config> {
    let text = read(path)?;
    // The parser's own message quotes the line it refuses.
    let file: File = toml::from_str(&text).map_err(|e| {
        let at = e.span().map_or(0, |span| span.start);
        let before = text.as_bytes().iter().take(at);
        let line = 1 + before.filter(|b| **b == b'\n').count();
        anyhow!("the configuration is not valid at line {line}")
    })?;
    merchant_client::key_id(&file.key_id).context("key_id")?;

    let limits = [
        u64::from(file.max_in_flight),
        u64::from(file.max_connections),
        u64::from(file.max_invoices_per_second),
        u64::from(file.max_verifies_per_second),
        u64::from(file.max_reads_per_second),
        file.connection_timeout_ms,
        file.header_timeout_ms,
        file.body_timeout_ms,
        file.write_timeout_ms,
        file.facilitator_timeout_ms,
        file.upstream_timeout_ms,
    ];
    if limits.contains(&0) {
        bail!("a cap or a timeout is 0");
    }

    let hosts = file.allowed_hosts.iter().map(|host| digest::host(host));
    let allowed_hosts = hosts
        .collect::<Result<Vec<_>, _>>()
        .context("allowed_hosts takes DNS names with no port")?;
    if allowed_hosts.is_empty() {
        bail!("allowed_hosts is empty");
    }

    let page = file.pay_page_origin.as_deref().map(page_origin);
    let pay_page_origin = page.transpose()?;

    if file.routes.is_empty() {
        bail!("there is no [[route]]");
    }
    let mut routes: Vec<Route> = Vec::with_capacity(file.routes.len());
    for (i, route) in file.routes.into_iter().enumerate() {
        let number = i + 1;
        let route = check(route).with_context(|| format!("route {number}"))?;
        let same = |r: &Route| r.method == route.method && r.path == route.path;
        if routes.iter().any(same) {
            bail!("route {number}: its method and path are listed twice");
        }
        routes.push(route);
    }

    let millis = Duration::from_millis;
    Ok(Config {
        facilitator: file.facilitator,
        key_id: file.key_id,
        upstream: file.upstream,
        key_file: file.key_file,
        listen: file.listen,
        allowed_hosts,
        pay_page_origin,
        routes,
        max_in_flight: usize::from(file.max_in_flight),
        max_connections: usize::from(file.max_connections),
        max_invoices_per_second: file.max_invoices_per_second,
        max_verifies_per_second: file.max_verifies_per_second,
        max_reads_per_second: file.max_reads_per_second,
        connection_timeout: millis(file.connection_timeout_ms),
        header_timeout: millis(file.header_timeout_ms),
        body_timeout: millis(file.body_timeout_ms),
        write_timeout: millis(file.write_timeout_ms),
        facilitator_timeout: millis(file.facilitator_timeout_ms),
        upstream_timeout: millis(file.upstream_timeout_ms),
    })
}

/// The text of the file, which decides where a call goes and what a route costs: it must be one
/// that only root and this user can change or put another in place of.
fn read(path: &Path) -> Result<String> {
    let what = "cannot read the configuration";
    let real = folders::followed(path).context(what)?;
    // Without NONBLOCK, opening a named pipe waits for a writer.
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits() as i32)
        .open(real)
        .context(what)?;
    // Checked on the open file, so what was checked is what is read.
    let meta = file.metadata().context(what)?;
    if !meta.is_file() {
        bail!("the configuration is not a regular file");
    }
    let uid = rustix::process::geteuid().as_raw();
    if !unchangeable(meta.uid(), meta.mode(), uid) {
        bail!(
            "the configuration may be changed by others: it must belong to root or to the user \
             of this process, and neither group nor others may write it"
        );
    }
    let mut text = String::new();
    file.read_to_string(&mut text).context(what)?;
    Ok(text)
}

/// Whether only root and the user `uid` may write a file with this owner and mode.
fn unchangeable(owner: u32, mode: u32, uid: u32) -> bool {
    (owner == 0 || owner == uid) && mode & 0o022 == 0
}

/// An origin in the one spelling a browser sends: any other would match no page.
fn page_origin(text: &str) -> Result<HeaderValue> {
    let refused = "pay_page_origin must be https to a name, or https or http to a loopback address, \
                   written as a browser writes an origin: scheme and host in lower case, a port only \
                   when it is not the usual one, and nothing after it";
    let (scheme, rest) = text.split_once("://").context(refused)?;
    // The last colon of an address in brackets is not that of a port.
    let (host, port) = match rest.rsplit_once(':') {
        Some((host, port)) if !port.ends_with(']') => (host, Some(port)),
        _ => (rest, None),
    };
    let address = loopback_ip(host).map(|ip| match ip {
        IpAddr::V4(ip) => ip.to_string(),
        IpAddr::V6(ip) => format!("[{ip}]"),
    });
    // A name is letters, digits and hyphens, so a `*` is none.
    let spelled = address.or_else(|| digest::host(host).ok());
    let usual = if scheme == "https" { 443 } else { 80 };
    let port_is_one = port.is_none_or(|port| {
        let number = port.parse::<u16>();
        number.is_ok_and(|n| n != 0 && n != usual && n.to_string() == port)
    });
    if !https_or_loopback_http(scheme, host) || spelled.as_deref() != Some(host) || !port_is_one {
        bail!("{refused}");
    }
    HeaderValue::from_str(text).ok().context(refused)
}

fn check(route: RouteFile) -> Result<Route> {
    let request = digest::Request {
        method: &route.method,
        host: "a",
        target: route.path.as_bytes(),
        body: digest::Body::NotPart,
    };
    let written = route.path.starts_with('/') && !route.path.contains('?');
    if !written || digest::of(&request).is_err() || !super::plain_path(&route.path) {
        bail!("its method or path is one no request is matched with");
    }
    if route.method == "CONNECT" {
        bail!("an answer to CONNECT carries no body, so a CONNECT route would sell nothing");
    }
    let lower = route.path.to_ascii_lowercase();
    if lower == "/.zenvoy" || lower.starts_with("/.zenvoy/") {
        bail!("a path under /.zenvoy/ is the proxy's own");
    }
    if !(1..=MAX_ZAT).contains(&route.amount_zat) {
        bail!("amount_zat is 0 or more than there is");
    }
    let forward_headers = route
        .forward_headers
        .iter()
        .map(|name| forwardable(name))
        .collect::<Result<_>>()?;
    let max_body_bytes = route
        .max_body_bytes
        .unwrap_or_else(|| body_limit(&route.method));
    Ok(Route {
        method: route.method,
        path: route.path,
        amount_zat: route.amount_zat,
        body_in_digest: route.body == BodyRule::Bytes,
        max_body_bytes: usize::try_from(max_body_bytes).context("max_body_bytes")?,
        forward_headers,
    })
}

/// A header a route may add to the ones that are forwarded. The proxy's own, those of one
/// connection, and those a server may take another host, method or path from are not.
fn forwardable(name: &str) -> Result<HeaderName> {
    let header = HeaderName::from_bytes(name.as_bytes())
        .map_err(|_| anyhow!("forward_headers holds what is not a header name"))?;
    // Some servers read `_` as `-`.
    let read = header.as_str().replace('_', "-");
    let reserved = [
        "connection",
        "keep-alive",
        "proxy-connection",
        "proxy-authenticate",
        "proxy-authorization",
        "te",
        "trailer",
        "transfer-encoding",
        "upgrade",
        "content-length",
        "expect",
        "host",
        "forwarded",
        "x-real-ip",
        "x-http-method",
        "x-http-method-override",
        "x-method-override",
        "x-original-url",
        "x-original-uri",
        "x-rewrite-url",
        "x-override-url",
        "x-original-host",
        "x-host",
    ];
    let prefixes = ["payment-", "zenvoy-", "x-forwarded-"];
    if reserved.contains(&read.as_str()) || prefixes.iter().any(|p| read.starts_with(p)) {
        bail!("forward_headers holds a reserved name");
    }
    Ok(header)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_caps_and_timeouts_left_out_are_the_ones_the_readme_gives() {
        assert_eq!(max_connections(), 512);
        assert_eq!(max_in_flight(), 64);
        assert_eq!(max_invoices_per_second(), 10);
        assert_eq!(max_verifies_per_second(), 20);
        assert_eq!(max_reads_per_second(), 10);
        assert_eq!(connection_timeout_ms(), 60_000);
        assert_eq!(header_timeout_ms(), 10_000);
        assert_eq!(body_timeout_ms(), 10_000);
        assert_eq!(write_timeout_ms(), 60_000);
        assert_eq!(facilitator_timeout_ms(), 10_000);
        assert_eq!(upstream_timeout_ms(), 30_000);
    }

    #[test]
    fn a_file_of_another_user_may_be_changed_by_them() {
        assert!(unchangeable(1000, 0o100_644, 1000));
        assert!(unchangeable(0, 0o100_644, 1000));
        assert!(!unchangeable(1001, 0o100_600, 1000));
        assert!(!unchangeable(1000, 0o100_620, 1000));
        assert!(!unchangeable(0, 0o100_602, 1000));
    }
}
