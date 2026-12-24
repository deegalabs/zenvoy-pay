//! The configuration of `serve`: what `init` writes, where to listen, and what each route costs.
//!
//! No error here quotes a value of the file: a key or a password may be pasted where a value
//! belongs.

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use hyper::header::HeaderName;
use merchant_client::digest;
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
    #[serde(default, rename = "route")]
    routes: Vec<RouteFile>,
    #[serde(default = "max_in_flight")]
    max_in_flight: u16,
    #[serde(default = "max_invoices_per_second")]
    max_invoices_per_second: u32,
    #[serde(default = "header_timeout_ms")]
    header_timeout_ms: u64,
    #[serde(default = "body_timeout_ms")]
    body_timeout_ms: u64,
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
    #[serde(default = "max_body_bytes")]
    max_body_bytes: u32,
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
fn max_invoices_per_second() -> u32 {
    10
}
fn header_timeout_ms() -> u64 {
    10_000
}
fn body_timeout_ms() -> u64 {
    30_000
}
fn facilitator_timeout_ms() -> u64 {
    10_000
}
fn upstream_timeout_ms() -> u64 {
    30_000
}
fn max_body_bytes() -> u32 {
    1024 * 1024
}

pub struct Config {
    pub facilitator: String,
    pub key_id: String,
    pub upstream: String,
    pub key_file: PathBuf,
    pub listen: SocketAddr,
    /// Each in the one spelling `digest::host` gives.
    pub allowed_hosts: Vec<String>,
    pub routes: Vec<Route>,
    pub max_in_flight: usize,
    pub max_invoices_per_second: u32,
    pub header_timeout: Duration,
    pub body_timeout: Duration,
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
    let text = std::fs::read_to_string(path).context("cannot read the configuration")?;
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
        u64::from(file.max_invoices_per_second),
        file.header_timeout_ms,
        file.body_timeout_ms,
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
        routes,
        max_in_flight: usize::from(file.max_in_flight),
        max_invoices_per_second: file.max_invoices_per_second,
        header_timeout: millis(file.header_timeout_ms),
        body_timeout: millis(file.body_timeout_ms),
        facilitator_timeout: millis(file.facilitator_timeout_ms),
        upstream_timeout: millis(file.upstream_timeout_ms),
    })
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
    Ok(Route {
        method: route.method,
        path: route.path,
        amount_zat: route.amount_zat,
        body_in_digest: route.body == BodyRule::Bytes,
        max_body_bytes: usize::try_from(route.max_body_bytes).context("max_body_bytes")?,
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
