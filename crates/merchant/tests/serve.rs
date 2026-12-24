//! `merchant serve`: what reaches the upstream, what the facilitator is asked, and what the payer
//! is answered.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::io::Write;
use std::net::TcpStream;
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};
use support::*;

#[test]
fn the_digest_is_of_the_request_received() {
    let proxy = Proxy::start();
    assert_eq!(proxy.get("/paid?a=1", &[]).status, 402);
    // The proof says nothing about the request: the digest is of what carries it.
    assert_eq!(proxy.pay("POST", "/paid?a=2", b"order one").status, 200);
    let calls = proxy.facilitator.calls();
    assert_eq!(calls[0].line, "POST /v1/invoices HTTP/1.1");
    assert_eq!(
        calls[0].json(),
        json!({ "request_digest": digest_of("GET", "/paid?a=1", b""), "amount": "100000" })
    );
    assert_eq!(calls[1].line, "POST /v1/verify HTTP/1.1");
    let paid = digest_of("POST", "/paid?a=2", b"order one");
    assert_eq!(
        calls[1].json(),
        json!({ "nonce": NONCE, "txid": TXID, "request_digest": paid })
    );
    // A host written another way is the same host, at the digest and at the upstream.
    let raw = b"GET /paid HTTP/1.1\r\nHost: SHOP.Example.\r\nConnection: close\r\n\r\n";
    assert_eq!(proxy.send(raw).status, 402);
    let last = proxy.facilitator.calls().pop().unwrap().json();
    assert_eq!(last["request_digest"], digest_of("GET", "/paid", b""));
}

#[test]
fn nothing_reaches_the_upstream_without_serve() {
    let proxy = Proxy::with("facilitator_timeout_ms = 500", ROUTES);
    let verify = |reply: Reply| *proxy.facilitator.verify.lock().unwrap() = reply;
    let refusal = json!({ "x402Version": 2, "error": "invalid-payload", "accepts": [] });
    let replayed = json!({ "x402Version": 2, "error": "payment-replayed", "accepts": [] });
    let again = json!({ "x402Version": 2, "accepts": [option()] });
    for (answer, envelope) in [
        (json!({ "result": "not-yet", "challenge": option() }), again),
        (json!({ "result": "already-served" }), replayed),
        (
            json!({ "result": "refused", "reason": "facilitator-canary" }),
            refusal,
        ),
    ] {
        verify(Reply::json(&answer));
        let response = proxy.pay("GET", "/paid", b"");
        assert_eq!(response.status, 402, "{answer}");
        assert_eq!(response.decoded("payment-required"), envelope, "{answer}");
        assert!(response.all("payment-response").is_empty());
    }
    let oversized = format!(
        r#"{{"result":"serve","network":"n","txid":"{}"}}"#,
        "a".repeat(20_000)
    );
    for reply in [
        Reply::json(&json!({ "result": "serve-later" })),
        Reply::json(&json!({ "result": "serve" })),
        Reply::of(500, served().to_string().as_bytes()),
        Reply::of(201, served().to_string().as_bytes()),
        Reply::of(200, b"not json"),
        Reply::of(200, oversized.as_bytes()),
        Reply::json(&served()).after(Duration::from_secs(3)),
    ] {
        verify(reply);
        let response = proxy.pay("GET", "/paid", b"");
        assert_eq!(response.status, 503);
        assert_eq!(response.body, b"the payment could not be checked\n");
    }
    assert_eq!(proxy.upstream.log.count(), 0);

    verify(Reply::json(&served()));
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(
        (response.status, &response.body[..]),
        (200, &b"the goods"[..])
    );
    assert_eq!(
        response.decoded("payment-response"),
        json!({ "success": true, "txid": TXID, "network": "zcash:testnet" })
    );
    assert_eq!(proxy.upstream.log.count(), 1);
    assert_eq!(proxy.facilitator.calls().len(), 11);
}

#[test]
fn a_facilitator_that_is_down_serves_nothing() {
    let down = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = down.local_addr().unwrap();
    drop(down);
    let upstream = Upstream::start();
    let text = config_text(
        &format!("http://{address}"),
        &format!("http://{}", upstream.address),
        "",
        ROUTES,
    );
    let (_dir, config) = configured(&text);
    let mut child = Command::new(env!("CARGO_BIN_EXE_merchant"))
        .args(["serve", "--config"])
        .arg(config)
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut first = String::new();
    let mut out = std::io::BufReader::new(child.stdout.take().unwrap());
    std::io::BufRead::read_line(&mut out, &mut first).unwrap();
    let proxy = first.trim_end().strip_prefix("listening on ").unwrap();
    let proxy = proxy.parse().unwrap();
    let unpaid = send(proxy, &raw("GET", "/paid", &[], b""));
    let paid = send(proxy, &raw("GET", "/paid", &[&support::proof()], b""));
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!((unpaid.status, paid.status), (503, 503));
    assert_eq!(upstream.log.count(), 0);
}

#[test]
fn an_invoice_call_that_fails_is_a_503() {
    let proxy = Proxy::with("facilitator_timeout_ms = 500", ROUTES);
    let mut extra = invoice();
    extra["challenge"]["resource"] = json!("a field the proxy would drop");
    for reply in [
        Reply::of(500, b"facilitator-canary"),
        Reply::of(429, invoice().to_string().as_bytes()),
        Reply::of(200, b"{}"),
        Reply::json(&extra),
        Reply::of(200, " ".repeat(20_000).as_bytes()),
        Reply::json(&invoice()).after(Duration::from_secs(3)),
    ] {
        *proxy.facilitator.invoices.lock().unwrap() = reply;
        let response = proxy.get("/paid", &[]);
        assert_eq!(response.status, 503);
        assert_eq!(response.body, b"no invoice could be made\n");
        assert_eq!(response.header("cache-control"), "no-store");
        assert!(response.all("payment-required").is_empty());
    }
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn every_402_is_no_store() {
    let proxy = Proxy::start();
    let cached = |reply: Reply| {
        reply
            .header("Cache-Control", "public, max-age=600")
            .header("PAYMENT-REQUIRED", "theirs")
            .header("PAYMENT-RESPONSE", "theirs")
            .header("PAYMENT-SIGNATURE", "theirs")
            .header("X-Kept", "yes")
    };
    let mut responses = vec![proxy.get("/paid", &[])];
    responses.push(proxy.get("/paid", &["PAYMENT-SIGNATURE: ?"]));
    for result in ["already-served", "refused"] {
        let answer = json!({ "result": result, "reason": "r" });
        *proxy.facilitator.verify.lock().unwrap() = Reply::json(&answer);
        responses.push(proxy.pay("GET", "/paid", b""));
    }
    for response in &responses {
        assert_eq!(response.status, 402);
        assert_eq!(response.header("cache-control"), "no-store");
    }
    *proxy.facilitator.verify.lock().unwrap() = Reply::json(&served());
    for status in [402, 200] {
        *proxy.upstream.reply.lock().unwrap() = cached(Reply::of(status, b"theirs"));
        let response = proxy.pay("GET", "/paid", b"");
        assert_eq!(response.status, status);
        assert_eq!(response.header("cache-control"), "no-store");
        assert!(response.all("payment-required").is_empty());
        assert!(response.all("payment-signature").is_empty());
        assert_eq!(response.decoded("payment-response")["success"], true);
        assert_eq!(response.header("x-kept"), "yes");
    }
}

#[test]
fn the_challenge_passes_the_buyer_vectors() {
    let vector = include_str!("../../../spec/vectors/x402/accept-memo-binding.json");
    let vector: Value = serde_json::from_str(vector).unwrap();
    assert_eq!(vector["expect"], "payable");
    let option = vector["body"]["accepts"][0].clone();
    let proxy = Proxy::start();
    let mut answer = invoice();
    answer["challenge"] = option.clone();
    *proxy.facilitator.invoices.lock().unwrap() = Reply::json(&answer);
    let response = proxy.get("/paid", &[]);
    assert_eq!(response.status, 402);
    assert_eq!(
        response.decoded("payment-required"),
        json!({ "x402Version": vector["body"]["x402Version"], "accepts": [option] })
    );
}

#[test]
fn the_upstream_receives_the_target_bytes_that_were_digested() {
    let proxy = Proxy::start();
    let long = format!("/paid?{}", "q=%2e%2F..//\\&".repeat(200));
    let targets = [
        "/paid?a=1&a=2",
        "/paid?b=%41",
        "/paid?",
        "/paid?x=/../y",
        &long,
    ];
    for (i, target) in targets.iter().enumerate() {
        assert_eq!(proxy.pay("GET", target, b"").status, 200, "{target}");
        let seen = proxy.upstream.log.all().remove(i);
        assert_eq!(seen.line, format!("GET {target} HTTP/1.1"));
        assert_eq!(seen.header("host"), HOST);
        let call = proxy.facilitator.calls().remove(i);
        assert_eq!(call.json()["request_digest"], digest_of("GET", target, b""));
    }
}

#[test]
fn a_path_the_upstream_could_read_as_another_route_is_refused() {
    let proxy = Proxy::start();
    for target in [
        "/a/../paid",
        "/paid/..",
        "/./paid",
        "/paid/.",
        "//paid",
        "/paid/",
        "/a//paid",
        "/paid\\x",
        "/a\\..\\paid",
        "/cheap/%2e%2e/paid",
        "/%2E%2E/paid",
        "/paid%2Fx",
        "/paid%2fx",
        "/paid%5Cx",
        "/paid%5cx",
    ] {
        assert_eq!(proxy.pay("GET", target, b"").status, 400, "{target}");
    }
    // Exact method and path: nothing near a route is the route.
    for (method, target) in [
        ("GET", "/Paid"),
        ("GET", "/paid;x"),
        ("GET", "/p%61id"),
        ("GET", "/paid/x"),
        ("GET", "/"),
        ("PUT", "/paid"),
        ("get", "/paid"),
        ("HEAD", "/paid"),
    ] {
        let status = proxy.pay(method, target, b"").status;
        assert_eq!(status, 404, "{method} {target}");
    }
    assert!(proxy.facilitator.calls().is_empty());
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn a_request_with_a_bad_form_or_host_is_refused_before_any_call() {
    let proxy = Proxy::start();
    let with = |line: &str, headers: &str| {
        let raw = format!("{line}\r\n{headers}Connection: close\r\n\r\n");
        proxy.send(raw.as_bytes()).status
    };
    let host = "Host: shop.example\r\n";
    let get = "GET /paid HTTP/1.1";
    for (line, headers, status) in [
        ("GET http://other.example/paid HTTP/1.1", host, 400),
        ("GET http://shop.example/paid HTTP/1.1", host, 400),
        ("OPTIONS * HTTP/1.1", host, 400),
        ("CONNECT shop.example:443 HTTP/1.1", host, 400),
        ("GET /paid HTTP/1.0", host, 400),
        (get, "", 400),
        (get, "Host: shop.example\r\nHost: shop.example\r\n", 400),
        (get, "Host: shop.example\r\nHost: other.example\r\n", 400),
        (get, "Host: shop.example:443\r\n", 400),
        (get, "Host: 127.0.0.1\r\n", 400),
        (get, "Host: other.example\r\n", 421),
        (get, "Host: shop.example\r\nUpgrade: websocket\r\n", 400),
    ] {
        assert_eq!(with(line, headers), status, "{line} {headers:?}");
    }
    let high = b"GET /paid?\xc3\xa9 HTTP/1.1\r\nHost: shop.example\r\nConnection: close\r\n\r\n";
    assert_eq!(proxy.send(high).status, 400);
    assert!(proxy.facilitator.calls().is_empty());
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn a_client_that_leaves_after_serve_does_not_stop_the_forward() {
    let proxy = Proxy::start();
    *proxy.facilitator.verify.lock().unwrap() =
        Reply::json(&served()).after(Duration::from_millis(700));
    let mut stream = TcpStream::connect(proxy.address).unwrap();
    stream
        .write_all(&raw("GET", "/paid", &[&support::proof()], b""))
        .unwrap();
    // The facilitator has the call, and so has decided, when the client leaves.
    proxy.facilitator.wait(1);
    drop(stream);
    assert_eq!(proxy.upstream.log.wait(1)[0].target(), "/paid");
}

#[test]
fn a_redirect_from_the_facilitator_or_the_upstream_is_not_followed() {
    let proxy = Proxy::start();
    let other = Upstream::start();
    let there = format!("http://{}/v1/verify", other.address);
    for status in [301, 302, 307, 308] {
        let redirect = Reply::of(status, b"").header("Location", &there);
        *proxy.facilitator.verify.lock().unwrap() = redirect.clone();
        assert_eq!(proxy.pay("GET", "/paid", b"").status, 503);
        *proxy.facilitator.invoices.lock().unwrap() = redirect.clone();
        assert_eq!(proxy.get("/paid", &[]).status, 503);
    }
    *proxy.facilitator.verify.lock().unwrap() = Reply::json(&served());
    *proxy.upstream.reply.lock().unwrap() = Reply::of(307, b"").header("Location", &there);
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(response.status, 307);
    assert_eq!(response.header("location"), there);
    assert_eq!(other.log.count(), 0);
}

#[test]
fn a_proof_over_4096_encoded_bytes_is_refused_before_decoding() {
    let proxy = Proxy::start();
    let value = |len: usize| {
        let base = json!({ "accepted": option(), "pad": "" }).to_string().len();
        let pad = "a".repeat(len / 4 * 3 - base);
        proof_of(
            json!({ "accepted": option(), "pad": pad })
                .to_string()
                .as_bytes(),
        )
    };
    let name = "PAYMENT-SIGNATURE: ".len();
    let (fits, over) = (value(4096), value(4100));
    assert_eq!((fits.len() - name, over.len() - name), (4096, 4100));
    assert_eq!(proxy.get("/paid", &[&fits]).status, 200);
    assert_eq!(proxy.facilitator.calls().len(), 1);
    // Valid base64 of a valid proof: only its length refuses it.
    let response = proxy.get("/paid", &[&over]);
    assert_eq!(response.status, 402);
    assert_eq!(
        response.decoded("payment-required")["error"],
        "invalid-payload"
    );
    assert_eq!(proxy.facilitator.calls().len(), 1);
}

#[test]
fn a_proof_that_cannot_be_read_gets_the_fixed_refusal_and_no_call() {
    let proxy = Proxy::start();
    let nonce = |n: Value| {
        let extra = json!({ "memoBinding": { "version": 1, "nonce": n } });
        proof_of(
            json!({ "accepted": { "extra": extra } })
                .to_string()
                .as_bytes(),
        )
    };
    let good = support::proof();
    for headers in [
        vec!["PAYMENT-SIGNATURE: ".to_owned()],
        vec!["PAYMENT-SIGNATURE: not base64!".to_owned()],
        vec![proof_of(b"not json")],
        vec![proof_of(b"{}")],
        vec![nonce(json!(null))],
        vec![nonce(json!(""))],
        vec![nonce(json!("a/b"))],
        vec![nonce(json!("a".repeat(65)))],
        vec![good.clone(), good],
    ] {
        let headers: Vec<&str> = headers.iter().map(String::as_str).collect();
        let response = proxy.get("/paid", &headers);
        assert_eq!(response.status, 402, "{headers:?}");
        assert_eq!(
            response.decoded("payment-required"),
            json!({ "x402Version": 2, "error": "invalid-payload", "accepts": [] })
        );
    }
    assert!(proxy.facilitator.calls().is_empty());
    // A proof without a transaction id is one the facilitator is asked about.
    assert_eq!(proxy.get("/paid", &[&nonce(json!("abc"))]).status, 200);
    let call = proxy.facilitator.calls().remove(0).json();
    assert_eq!(call.get("txid"), None);
}

#[test]
fn a_header_cannot_choose_another_route_at_the_upstream() {
    let routes = ROUTES.replace(
        "max_body_bytes = 64",
        "max_body_bytes = 64\nforward_headers = [\"X-Order\"]",
    );
    let proxy = Proxy::with("", &routes);
    let sent = [
        "Accept: text/plain",
        "Accept-Encoding: gzip",
        "Accept-Language: en",
        "Content-Type: text/x",
        "User-Agent: buyer",
        "X-Order: 1",
        "X-Order: 2",
        "X-HTTP-Method-Override: DELETE",
        "X-Original-URL: /admin",
        "X-Rewrite-URL: /admin",
        "Forwarded: for=1.2.3.4",
        "X-Forwarded-For: 1.2.3.4",
        "X-Forwarded-Host: other.example",
        "X-Real-IP: 1.2.3.4",
        "Zenvoy-Key-Id: forged",
        "Zenvoy-Mac: forged",
        "Cookie: a=b",
        "Authorization: x",
        "Expect: 100-continue",
        "TE: trailers",
        "Keep-Alive: 1",
        "Connection: Accept-Language",
    ];
    let proof = support::proof();
    let headers: Vec<&str> = sent.iter().copied().chain([proof.as_str()]).collect();
    assert_eq!(proxy.request("POST", "/paid", &headers, b"b").status, 200);
    // Only the route that lists a header forwards it.
    assert_eq!(proxy.request("GET", "/paid", &headers, b"").status, 200);
    let names = |seen: &Seen| {
        let mut names: Vec<_> = seen.headers.iter().map(|(n, _)| n.to_lowercase()).collect();
        names.sort();
        names
    };
    let seen = proxy.upstream.log.all();
    assert_eq!(
        names(&seen[0]),
        [
            "accept",
            "accept-encoding",
            "content-length",
            "content-type",
            "host",
            "user-agent",
            "x-order",
            "x-order",
        ]
    );
    assert_eq!(seen[0].all("x-order"), ["1", "2"]);
    assert_eq!(seen[0].header("content-length"), "1");
    assert!(!names(&seen[1]).contains(&"x-order".to_owned()));
    assert_eq!(seen[1].header("content-length"), "0");
}

#[test]
fn the_client_framing_is_never_passed_on() {
    let proxy = Proxy::start();
    let proof = support::proof();
    let send = |framing: &str, body: &str| {
        let raw = format!(
            "POST /paid HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n{proof}\r\n\
             {framing}\r\n\r\n{body}"
        );
        proxy.send(raw.as_bytes()).status
    };
    assert_eq!(send("Content-Length: 4\r\nContent-Length: 5", "abcde"), 400);
    assert!(proxy.facilitator.calls().is_empty());
    let chunked = "4\r\nabcd\r\n0\r\n\r\n";
    let cases = [
        ("Content-Length: 4\r\nContent-Length: 4", "abcd"),
        ("Transfer-Encoding: chunked", chunked),
        ("Content-Length: 99\r\nTransfer-Encoding: chunked", chunked),
        ("Transfer-Encoding: chunked\r\nContent-Length: 2", chunked),
    ];
    for (i, (framing, body)) in cases.into_iter().enumerate() {
        assert_eq!(send(framing, body), 200, "{framing}");
        let seen = proxy.upstream.log.all().remove(i);
        assert_eq!(seen.body, b"abcd", "{framing}");
        assert_eq!(seen.all("content-length"), ["4"], "{framing}");
        assert!(seen.all("transfer-encoding").is_empty(), "{framing}");
        let call = proxy.facilitator.calls().remove(i).json();
        assert_eq!(call["request_digest"], digest_of("POST", "/paid", b"abcd"));
    }
}

#[test]
fn a_body_over_the_limit_of_its_route_is_refused() {
    let proxy = Proxy::start();
    let big = [b'a'; 65];
    assert_eq!(proxy.pay("POST", "/paid", &big).status, 413);
    let chunked = format!(
        "POST /paid HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n\
         Transfer-Encoding: chunked\r\n\r\n41\r\n{}\r\n0\r\n\r\n",
        "a".repeat(65)
    );
    assert_eq!(proxy.send(chunked.as_bytes()).status, 413);
    assert!(proxy.facilitator.calls().is_empty());
    assert_eq!(proxy.pay("POST", "/paid", &big[..64]).status, 200);
}

#[test]
fn a_body_that_is_not_part_of_the_digest_is_still_forwarded() {
    let routes = ROUTES.replace("body = \"bytes\"", "body = \"not-part\"");
    let proxy = Proxy::with("", &routes);
    assert_eq!(proxy.pay("POST", "/paid", b"anything").status, 200);
    let empty_line = {
        use merchant_client::digest::{of, Body, Request};
        let request = Request {
            method: "POST",
            host: HOST,
            target: b"/paid",
            body: Body::NotPart,
        };
        hex::encode(of(&request).unwrap())
    };
    let call = proxy.facilitator.calls().remove(0).json();
    assert_eq!(call["request_digest"], empty_line);
    assert_eq!(proxy.upstream.log.all()[0].body, b"anything");
}

#[test]
fn an_upstream_that_fails_is_a_502_with_the_payment_answer() {
    let proxy = Proxy::with("upstream_timeout_ms = 500", ROUTES);
    for reply in [
        Reply::of(200, b"late").after(Duration::from_secs(3)),
        Reply::of(200, &vec![b'a'; 10 * 1024 * 1024 + 1]),
    ] {
        *proxy.upstream.reply.lock().unwrap() = reply;
        let response = proxy.pay("GET", "/paid", b"");
        assert_eq!(response.status, 502);
        assert_eq!(response.body, b"the shop did not answer\n");
        assert_eq!(response.header("cache-control"), "no-store");
        assert_eq!(response.decoded("payment-response")["txid"], TXID);
    }
}

#[test]
fn requests_over_a_cap_are_answered_503() {
    let proxy = Proxy::with("max_in_flight = 1", ROUTES);
    *proxy.facilitator.verify.lock().unwrap() =
        Reply::json(&served()).after(Duration::from_millis(700));
    let mut stream = TcpStream::connect(proxy.address).unwrap();
    stream
        .write_all(&raw("GET", "/paid", &[&support::proof()], b""))
        .unwrap();
    proxy.facilitator.wait(1);
    // Still counted after its client left: the forward goes on.
    drop(stream);
    assert_eq!(proxy.get("/paid", &[]).status, 503);
    proxy.upstream.log.wait(1);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(proxy.get("/paid", &[]).status, 402);

    let proxy = Proxy::with("max_invoices_per_second = 2", ROUTES);
    let statuses: Vec<_> = (0..4).map(|_| proxy.get("/paid", &[]).status).collect();
    assert_eq!(statuses, [402, 402, 503, 503]);
    assert_eq!(proxy.facilitator.calls().len(), 2);
    // Paid requests are not counted with the invoices.
    assert_eq!(proxy.pay("GET", "/paid", b"").status, 200);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(proxy.get("/paid", &[]).status, 402);
}

#[test]
fn the_log_holds_nothing_of_a_payment() {
    let proxy = Proxy::with("facilitator_timeout_ms = 500", ROUTES);
    let target = "/paid?query-canary=1";
    proxy.get(target, &[]);
    proxy.pay("GET", target, b"");
    proxy.get("/path-canary", &[]);
    proxy.request("METHODCANARY", target, &[], b"");
    for reply in [
        Reply::of(500, b"facilitator-canary"),
        Reply::of(200, b"facilitator-canary"),
    ] {
        *proxy.facilitator.verify.lock().unwrap() = reply.clone();
        *proxy.facilitator.invoices.lock().unwrap() = reply;
        proxy.pay("GET", target, b"");
        proxy.get(target, &[]);
    }
    let calls = proxy.facilitator.calls();
    let mut secret = vec![
        KEY.to_owned(),
        KEY_ID.to_owned(),
        NONCE.to_owned(),
        TXID.to_owned(),
        digest_of("GET", target, b""),
        proxy.upstream.address.to_string(),
        "canary".to_owned(),
        "CANARY".to_owned(),
    ];
    for call in &calls {
        secret.push(call.header("zenvoy-mac").to_owned());
        secret.push(call.header("zenvoy-request-id").to_owned());
    }
    let log = proxy.stop();
    assert!(log.contains("GET route=1 status=402 "), "{log}");
    assert!(log.contains("GET route=1 status=200 "), "{log}");
    assert!(log.contains("- route=- status=404 "), "{log}");
    for text in secret {
        assert!(!log.contains(&text), "{text} in {log}");
    }
}

/// `serve` with this configuration stops with one line, which quotes no value.
fn refused_at_start(text: &str, why: &str) {
    let (_dir, config) = configured(text);
    // Run with a time limit: a proxy that started would not end.
    let out = Command::new("timeout")
        .arg("20")
        .arg(env!("CARGO_BIN_EXE_merchant"))
        .args(["serve", "--config"])
        .arg(config)
        .output()
        .unwrap();
    let all = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{text}\n{all}");
    assert!(
        all.starts_with("merchant: ") && all.contains(why),
        "{why}: {all}"
    );
    assert!(!all.contains("canary") && !all.contains(KEY), "{all}");
    assert!(out.stdout.is_empty());
}

const FACILITATOR: &str = "https://facilitator.example";
const UPSTREAM: &str = "http://127.0.0.1:8080";

#[test]
fn a_start_with_an_unsafe_address_or_route_is_refused() {
    for upstream in [
        "https://127.0.0.1:8080",
        "http://10.0.0.1:8080",
        "http://localhost:8080",
        "http://canary.example",
        "http://127.0.0.1:8080/canary",
        "http://canary@127.0.0.1:8080",
    ] {
        let text = config_text(FACILITATOR, upstream, "", ROUTES);
        refused_at_start(&text, "upstream must be http to a loopback IP address");
    }
    for facilitator in [
        "http://canary.example",
        "http://localhost:1",
        "https://canary@facilitator.example",
        "https://facilitator.example/canary",
        "ftp://127.0.0.1",
    ] {
        let text = config_text(facilitator, UPSTREAM, "", ROUTES);
        refused_at_start(&text, "facilitator must be https");
    }
    let route = |path: &str| ROUTES.replacen("/paid", path, 1);
    for (path, why) in [
        ("/.zenvoy/canary", "under /.zenvoy/"),
        ("/.zenvoy", "under /.zenvoy/"),
        ("/a/../canary", "path"),
        ("/canary/", "path"),
        ("/canary%2F", "path"),
        ("/canary?a=1", "path"),
        ("canary", "path"),
    ] {
        refused_at_start(&config_text(FACILITATOR, UPSTREAM, "", &route(path)), why);
    }
    for (from, to, why) in [
        ("method = \"POST\"", "method = \"GET\"", "twice"),
        ("amount_zat = 100000", "amount_zat = 0", "amount_zat"),
        ("body = \"bytes\"", "body = \"canary\"", "line "),
        ("max_body_bytes = 64", "free = true", "line "),
    ] {
        let routes = ROUTES.replacen(from, to, 1);
        refused_at_start(&config_text(FACILITATOR, UPSTREAM, "", &routes), why);
    }
    for top in ["max_in_flight = 0", "facilitator_timeout_ms = 0"] {
        refused_at_start(&config_text(FACILITATOR, UPSTREAM, top, ROUTES), "0");
    }
    let good = config_text(FACILITATOR, UPSTREAM, "", ROUTES);
    let hosts = "allowed_hosts = [\"shop.example\"]";
    for to in [
        "allowed_hosts = []",
        "allowed_hosts = [\"canary.example:443\"]",
    ] {
        refused_at_start(&good.replace(hosts, to), "allowed_hosts");
    }
    refused_at_start(&config_text(FACILITATOR, UPSTREAM, "", ""), "route");
}

#[test]
fn a_reserved_header_in_forward_headers_is_refused_at_start() {
    for name in [
        "Connection",
        "Keep-Alive",
        "Proxy-Authorization",
        "Proxy-Connection",
        "TE",
        "Trailer",
        "Transfer-Encoding",
        "Upgrade",
        "Content-Length",
        "Expect",
        "host",
        "PAYMENT-SIGNATURE",
        "payment-anything",
        "Zenvoy-Mac",
        "Forwarded",
        "X-Forwarded-For",
        "x_forwarded_proto",
        "X-Real-IP",
        "X-HTTP-Method",
        "X-HTTP-Method-Override",
        "X-Method-Override",
        "X-Original-URL",
        "X-Original-URI",
        "X-Rewrite-URL",
        "not a name",
    ] {
        let routes = ROUTES.replacen(
            "body = \"bytes\"",
            &format!("body = \"bytes\"\nforward_headers = [\"{name}\"]"),
            1,
        );
        let text = config_text(FACILITATOR, UPSTREAM, "", &routes);
        refused_at_start(&text, "forward_headers");
    }
}
