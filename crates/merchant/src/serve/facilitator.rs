//! The calls to the facilitator: each body is serialised once, those bytes are signed, and those
//! bytes are sent (`spec/v1.md` 2.8).

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use merchant_client::{api, mac};
use rand::rngs::SysRng;
use rand::TryRng;
use reqwest::{redirect, Client, Url};
use serde::de::DeserializeOwned;
use serde::Serialize;

/// The most of an answer that is read.
const MAX_ANSWER: usize = 16 * 1024;

/// Why the facilitator gave no answer this proxy acts on. It carries nothing of what was said.
#[derive(Clone, Copy)]
pub enum Failed {
    /// The call could not be made: it could not be serialised or signed.
    Call,
    Unreachable,
    Deadline,
    Status(u16),
    /// Too long, cut short or not of the agreed shape.
    Answer,
}

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Call => f.write_str("not-sent"),
            Self::Unreachable => f.write_str("unreachable"),
            Self::Deadline => f.write_str("timeout"),
            Self::Status(status) => write!(f, "status-{status}"),
            Self::Answer => f.write_str("bad-answer"),
        }
    }
}

pub struct Facilitator {
    client: Client,
    origin: String,
    key_id: String,
    key: mac::Key,
}

impl Facilitator {
    pub fn new(url: &str, key_id: String, key: mac::Key, deadline: Duration) -> Result<Self> {
        pay_core::tls::check_installed()?;
        let refused = "the facilitator must be https, or http to a loopback address, with no \
                       user, path or query";
        let url = Url::parse(url).ok().context(refused)?;
        let host = url.host_str().unwrap_or_default();
        let user = !url.username().is_empty() || url.password().is_some();
        let more = url.path() != "/" || url.query().is_some() || url.fragment().is_some();
        if user || more || !pay_core::endpoint::https_or_loopback_http(url.scheme(), host) {
            bail!("{refused}");
        }
        // No proxy from the environment, and no redirect: a signed call goes to this address.
        let client = Client::builder()
            .timeout(deadline)
            .redirect(redirect::Policy::none())
            .no_proxy()
            .build()
            .context("the client of the facilitator")?;
        Ok(Self {
            client,
            origin: url.origin().ascii_serialization(),
            key_id,
            key,
        })
    }

    /// One signed `POST`. Only a 200 with an answer of the agreed shape is one.
    pub async fn call<B: Serialize, A: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<A, Failed> {
        let body = serde_json::to_vec(body).map_err(|_| Failed::Call)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH);
        let timestamp = now.map_err(|_| Failed::Call)?.as_millis().to_string();
        let mut id = [0; 16];
        SysRng.try_fill_bytes(&mut id).map_err(|_| Failed::Call)?;
        let id = URL_SAFE_NO_PAD.encode(id);
        let tag = sign(&self.key, path, &timestamp, &id, &body).map_err(|_| Failed::Call)?;

        let request = self
            .client
            .post(format!("{}{path}", self.origin))
            .header("content-type", "application/json")
            .header(api::KEY_ID, &self.key_id)
            .header(api::TIMESTAMP, timestamp)
            .header(api::REQUEST_ID, id)
            .header(api::MAC, tag)
            .body(body);
        // The error's own text names the address.
        let failed = |timeout: bool, other: Failed| if timeout { Failed::Deadline } else { other };
        let sent = request.send().await;
        let mut response = sent.map_err(|e| failed(e.is_timeout(), Failed::Unreachable))?;
        let status = response.status().as_u16();
        if status != 200 {
            return Err(Failed::Status(status));
        }
        let mut answer = Vec::new();
        let cut = |timeout| failed(timeout, Failed::Answer);
        while let Some(chunk) = response.chunk().await.map_err(|e| cut(e.is_timeout()))? {
            if answer.len() + chunk.len() > MAX_ANSWER {
                return Err(Failed::Answer);
            }
            answer.extend_from_slice(&chunk);
        }
        serde_json::from_slice(&answer).map_err(|_| Failed::Answer)
    }
}

/// The MAC header of a `POST` of `body` to `path`.
fn sign(
    key: &mac::Key,
    path: &str,
    timestamp_ms: &str,
    request_id: &str,
    body: &[u8],
) -> Result<String, merchant_client::Error> {
    let call = mac::Call {
        method: "POST",
        target: path.as_bytes(),
        timestamp_ms,
        request_id,
        body,
    };
    Ok(hex::encode(mac::tag(key.bytes(), &call)?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_failure_has_a_fixed_label_for_the_log() {
        for (failed, label) in [
            (Failed::Call, "not-sent"),
            (Failed::Unreachable, "unreachable"),
            (Failed::Deadline, "timeout"),
            (Failed::Status(401), "status-401"),
            (Failed::Answer, "bad-answer"),
        ] {
            assert_eq!(failed.to_string(), label);
        }
    }

    #[test]
    fn the_key_file_signs_as_the_vectors_say() {
        let vectors = include_str!("../../../../spec/vectors/mac.json");
        let vectors: serde_json::Value = serde_json::from_str(vectors).unwrap();
        let posts = vectors["accepted"].as_array().unwrap().iter();
        // A key file holds 32 bytes; the vectors also sign with longer keys.
        let held = |v: &&serde_json::Value| {
            v["method"] == "POST" && v["key_hex"].as_str().is_some_and(|k| k.len() == 64)
        };
        let posts: Vec<_> = posts.filter(held).collect();
        assert!(!posts.is_empty());
        for vector in posts {
            let text = |name: &str| vector[name].as_str().unwrap();
            // The text a key file holds.
            let key = mac::Key::from_hex(text("key_hex").as_bytes()).unwrap();
            let tag = sign(
                &key,
                text("target"),
                text("timestamp_ms"),
                text("request_id"),
                &hex::decode(text("body_hex")).unwrap(),
            );
            assert_eq!(tag.unwrap(), text("mac_hex"));
        }
    }
}
