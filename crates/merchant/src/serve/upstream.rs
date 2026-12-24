//! The call to the merchant's own server: one plain connection to this machine for each request.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::{Request, Response, Uri};
use hyper_util::rt::TokioIo;
use tokio::net::TcpStream;
use tokio::task::JoinSet;

/// The most of an answer that is read.
const MAX_ANSWER: usize = 10 * 1024 * 1024;

pub struct Upstream {
    address: SocketAddr,
    deadline: Duration,
}

impl Upstream {
    pub fn new(url: &str, deadline: Duration) -> Result<Self> {
        let address = loopback(url)
            .context("the upstream must be http to a loopback IP address, with no user or path")?;
        Ok(Self { address, deadline })
    }

    /// Sends one request and reads its answer whole. No redirect is followed.
    pub async fn send(&self, request: Request<Full<Bytes>>) -> Option<Response<Bytes>> {
        let exchange = async {
            let stream = TcpStream::connect(self.address).await.ok()?;
            let io = TokioIo::new(stream);
            let (mut sender, connection) = hyper::client::conn::http1::handshake(io).await.ok()?;
            // Ended with this exchange, however it ends.
            let mut tasks = JoinSet::new();
            tasks.spawn(connection);
            let (head, body) = sender.send_request(request).await.ok()?.into_parts();
            let body = Limited::new(body, MAX_ANSWER).collect().await.ok()?;
            Some(Response::from_parts(head, body.to_bytes()))
        };
        tokio::time::timeout(self.deadline, exchange).await.ok()?
    }
}

/// The address of `http://<loopback IP>[:port]`.
fn loopback(url: &str) -> Option<SocketAddr> {
    let uri: Uri = url.parse().ok()?;
    let authority = uri.authority()?;
    let rest = uri.path_and_query().map_or("/", |p| p.as_str());
    if uri.scheme_str() != Some("http") || authority.as_str().contains('@') || rest != "/" {
        return None;
    }
    let ip = pay_core::endpoint::loopback_ip(authority.host())?;
    Some(SocketAddr::new(ip, authority.port_u16().unwrap_or(80)))
}
