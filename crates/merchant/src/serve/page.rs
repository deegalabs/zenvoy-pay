//! `POST /.zenvoy/v1/invoice`: the pay page asks, by a nonce, what its payer may see of the
//! invoice. The page has no key, so the proxy signs the question and gives the answer back as it
//! read it: it decides nothing about the invoice. The request never reaches the upstream.

use http_body_util::Full;
use hyper::body::{Bytes, Incoming};
use hyper::header::{self, HeaderMap, HeaderValue};
use hyper::{Method, Response, StatusCode};
use merchant_client::api::{self, ReadAnswer, ReadRequest};

use super::{text, Outcome, Proxy, Why};

/// The whole target: a query is another one, so that no nonce is taken from it.
pub const TARGET: &str = "/.zenvoy/v1/invoice";
/// The most of a body that is read: a nonce of 64 characters fits, with its name.
pub const MAX_BODY: usize = 128;
const METHODS: &str = "POST, OPTIONS";
const JSON: &str = "application/json";

impl Proxy {
    /// Answers a request to [`TARGET`] for the page at `origin`. Every answer names that origin
    /// and no other, whatever the request says of itself: a browser on any other page refuses it.
    pub(super) async fn page(
        &self,
        origin: &HeaderValue,
        method: &Method,
        headers: &HeaderMap,
        body: Incoming,
    ) -> Outcome {
        let (mut answer, why) = match *method {
            Method::POST => self.read_invoice(headers, body).await,
            Method::OPTIONS => (preflight(), None),
            _ => (not_allowed(), None),
        };
        let named = header::ACCESS_CONTROL_ALLOW_ORIGIN;
        answer.headers_mut().insert(named, origin.clone());
        (answer, why)
    }

    async fn read_invoice(&self, headers: &HeaderMap, body: Incoming) -> Outcome {
        // A browser sends any other type to another origin without asking first.
        if !is_json(headers) {
            let said = "the body must be application/json\n";
            return (text(StatusCode::UNSUPPORTED_MEDIA_TYPE, said), None);
        }
        let (body, _held) = match self.read(body, MAX_BODY, &self.page_bytes).await {
            Ok(read) => read,
            Err((status, said, why)) => return (text(status, said), why),
        };
        let Ok(request) = api::read::<ReadRequest>(&body) else {
            let said = "the body is refused\n";
            return (text(StatusCode::BAD_REQUEST, said), None);
        };
        let unread = |why| {
            let said = "the invoice could not be read\n";
            (text(StatusCode::SERVICE_UNAVAILABLE, said), Some(why))
        };
        // Held until the answer is made: the call takes a file, as that of any other request does.
        // The first is the reads' share, which leaves the rest to who pays.
        let permits = (self.reading.try_acquire(), self.in_flight.try_acquire());
        let (Ok(_reading), Ok(_permit)) = permits else {
            return unread(Why::Cap("max_in_flight"));
        };
        if !self.reads.take() {
            return unread(Why::Cap("max_reads_per_second"));
        }
        let answer: ReadAnswer = match self.facilitator.call(api::READ, &request).await {
            Ok(answer) => answer,
            Err(failed) => return unread(Why::Call(failed)),
        };
        // An answer with a `result` this side does not know cannot be written.
        let Ok(json) = serde_json::to_vec(&answer) else {
            return unread(Why::UnknownAnswer);
        };
        let mut answer = Response::new(Full::new(Bytes::from(json)));
        let kind = HeaderValue::from_static(JSON);
        answer.headers_mut().insert(header::CONTENT_TYPE, kind);
        (answer, None)
    }
}

/// What a browser asks before it sends JSON to another origin.
fn preflight() -> super::Answer {
    let mut answer = text(StatusCode::NO_CONTENT, "");
    let headers = answer.headers_mut();
    let (methods, names) = (
        header::ACCESS_CONTROL_ALLOW_METHODS,
        header::ACCESS_CONTROL_ALLOW_HEADERS,
    );
    headers.insert(methods, HeaderValue::from_static("POST"));
    headers.insert(names, HeaderValue::from_static("content-type"));
    answer
}

fn not_allowed() -> super::Answer {
    let said = "this path takes POST\n";
    let mut answer = text(StatusCode::METHOD_NOT_ALLOWED, said);
    let methods = HeaderValue::from_static(METHODS);
    answer.headers_mut().insert(header::ALLOW, methods);
    answer
}

/// Whether the one `Content-Type` is JSON, with parameters or without.
fn is_json(headers: &HeaderMap) -> bool {
    let mut values = headers.get_all(header::CONTENT_TYPE).iter();
    let (Some(value), None) = (values.next(), values.next()) else {
        return false;
    };
    let kind = value.to_str().ok().and_then(|v| v.split(';').next());
    kind.is_some_and(|kind| kind.trim().eq_ignore_ascii_case(JSON))
}
