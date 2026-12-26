//! The calls to the merchant's own server: one plain connection to this machine for each request,
//! opened before the payment is checked, so that nothing of this proxy's own is left to fail once
//! the facilitator has said `serve`.

use std::net::SocketAddr;
use std::time::Duration;

use anyhow::{Context, Result};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Bytes;
use hyper::client::conn::http1::SendRequest;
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

    /// A connection that carries no request yet.
    pub async fn connect(&self) -> Option<Connection> {
        let open = tokio::time::timeout(self.deadline, self.dial());
        open.await.ok()?
    }

    async fn dial(&self) -> Option<Connection> {
        let stream = TcpStream::connect(self.address).await.ok()?;
        let io = TokioIo::new(stream);
        let (sender, connection) = hyper::client::conn::http1::handshake(io).await.ok()?;
        let mut tasks = JoinSet::new();
        tasks.spawn(connection);
        Some(Connection {
            sender,
            _tasks: tasks,
        })
    }

    /// Sends one request and reads its answer whole. No redirect is followed.
    pub async fn send(
        &self,
        mut open: Connection,
        request: Request<Full<Bytes>>,
    ) -> Option<Response<Bytes>> {
        let exchange = async {
            let response = match open.sender.try_send_request(request).await {
                Ok(response) => response,
                // Given back only if none of it was written: the server closed the connection
                // while it was idle, and the request goes over a new one.
                Err(mut failed) => {
                    let request = failed.take_message()?;
                    open = self.dial().await?;
                    open.sender.send_request(request).await.ok()?
                }
            };
            let (head, body) = response.into_parts();
            let body = Limited::new(body, MAX_ANSWER).collect().await.ok()?;
            Some(Response::from_parts(head, body.to_bytes()))
        };
        tokio::time::timeout(self.deadline, exchange).await.ok()?
    }
}

pub struct Connection {
    sender: SendRequest<Full<Bytes>>,
    /// Ends the connection when this value is dropped.
    _tasks: JoinSet<hyper::Result<()>>,
}

/// The address of `http://<loopback IP>[:port]`.
fn loopback(url: &str) -> Option<SocketAddr> {
    let uri: Uri = url.parse().ok()?;
    let authority = uri.authority()?;
    let rest = uri.path_and_query().map_or("/", |p| p.as_str());
    // The parser drops a fragment without a word.
    let extra = url.contains('#') || authority.as_str().contains('@') || rest != "/";
    if uri.scheme_str() != Some("http") || extra {
        return None;
    }
    let ip = pay_core::endpoint::loopback_ip(authority.host())?;
    // A port that is written must be one: 80 is for none written.
    let port = if authority.as_str() == authority.host() {
        80
    } else {
        authority.port_u16().filter(|port| *port != 0)?
    };
    Some(SocketAddr::new(ip, port))
}
