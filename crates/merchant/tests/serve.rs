//! `merchant serve`: what reaches the upstream, what the facilitator is asked, and what the payer
//! is answered.

// clippy.toml allows this in test functions, not in the helpers of an integration test.
#![allow(clippy::unwrap_used)]

mod support;

use std::collections::HashSet;
use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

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
fn each_call_is_signed_at_its_own_time_and_with_an_id_of_its_own() {
    let now = || {
        let since = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        u64::try_from(since.as_millis()).unwrap()
    };
    let proxy = Proxy::start();
    let mut ids = HashSet::new();
    for done in 0..4 {
        let before = now();
        if done % 2 == 0 {
            proxy.get("/paid", &[]);
        } else {
            proxy.pay("GET", "/paid", b"");
        }
        let after = now();
        let call = proxy.facilitator.calls().pop().unwrap();
        let signed: u64 = call.header("zenvoy-timestamp").parse().unwrap();
        assert!((before..=after).contains(&signed), "{signed}");
        ids.insert(call.header("zenvoy-request-id").to_owned());
    }
    assert_eq!(ids.len(), 4);
}

#[test]
fn nothing_reaches_the_upstream_without_serve() {
    let proxy = Proxy::with("facilitator_timeout_ms = 500", ROUTES);
    let verify = |reply: Reply| *proxy.facilitator.verify.lock().unwrap() = reply;
    let refusal = json!({ "x402Version": 2, "error": "invalid-payload", "accepts": [] });
    let replayed = json!({ "x402Version": 2, "error": "payment-replayed", "accepts": [] });
    let again = json!({ "x402Version": 2, "accepts": [option()] });
    for (answer, envelope) in [
        (not_yet(), again),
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
    // A good answer, but longer than is read: only its length refuses it.
    let oversized = format!("{}{}", served(), " ".repeat(20_000));
    for reply in [
        Reply::json(&json!({ "result": "serve-later" })),
        Reply::json(&json!({ "result": "serve" })),
        Reply::of(500, served().to_string().as_bytes()),
        Reply::of(201, served().to_string().as_bytes()),
        Reply::of(200, b"not json"),
        // The fields of a `serve` in their order, with no names: a derived reader alone takes it.
        Reply::json(&json!(["serve", TXID, "zcash:testnet"])),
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
    assert_eq!(proxy.facilitator.calls().len(), 12);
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
    let unknown = |place: &str| {
        let mut answer = invoice();
        answer.pointer_mut(place).unwrap()["resource"] = json!("a field the proxy would drop");
        Reply::json(&answer)
    };
    for reply in [
        Reply::of(500, b"facilitator-canary"),
        Reply::of(429, invoice().to_string().as_bytes()),
        Reply::of(200, b"{}"),
        unknown("/challenge"),
        unknown("/challenge/extra"),
        unknown("/challenge/extra/memoBinding"),
        // A good invoice, but longer than is read: only its length refuses it.
        Reply::of(
            200,
            format!("{}{}", invoice(), " ".repeat(20_000)).as_bytes(),
        ),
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
            .header("Content-Type", "text/kept")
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
        assert_eq!(response.header("content-type"), "text/kept");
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
    let txid = |t: Value| {
        let value = json!({ "accepted": option(), "payload": { "txid": t } });
        proof_of(value.to_string().as_bytes())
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
        vec![txid(json!(""))],
        vec![txid(json!(TXID.to_uppercase()))],
        vec![txid(json!(TXID[1..]))],
        vec![txid(json!(1))],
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
    for without in [nonce(json!("abc")), txid(json!(null))] {
        assert_eq!(proxy.get("/paid", &[&without]).status, 200);
        let call = proxy.facilitator.calls().pop().unwrap().json();
        assert_eq!(call.get("txid"), None);
    }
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
            "connection",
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
        "http://127.0.0.1:99999",
        "http://127.0.0.1:canary",
        "http://127.0.0.1:",
        "http://127.0.0.1:0",
        "http://[::1]:",
        "http://127.0.0.1:8080#canary",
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
        ("/.Zenvoy/canary", "under /.zenvoy/"),
        ("/canary x", "path"),
    ] {
        refused_at_start(&config_text(FACILITATOR, UPSTREAM, "", &route(path)), why);
    }
    for (from, to, why) in [
        ("method = \"POST\"", "method = \"GET\"", "twice"),
        ("amount_zat = 100000", "amount_zat = 0", "amount_zat"),
        ("body = \"bytes\"", "body = \"canary\"", "line "),
        ("max_body_bytes = 64", "free = true", "line "),
        (
            "amount_zat = 100000",
            "amount_zat = 2100000000000001",
            "amount_zat",
        ),
        ("method = \"POST\"", "method = \"PO ST\"", "method or path"),
        ("method = \"POST\"", "method = \"CONNECT\"", "CONNECT"),
    ] {
        let routes = ROUTES.replacen(from, to, 1);
        refused_at_start(&config_text(FACILITATOR, UPSTREAM, "", &routes), why);
    }
    for name in [
        "max_in_flight",
        "max_connections",
        "max_invoices_per_second",
        "max_verifies_per_second",
        "max_reads_per_second",
        "connection_timeout_ms",
        "header_timeout_ms",
        "body_timeout_ms",
        "write_timeout_ms",
        "facilitator_timeout_ms",
        "upstream_timeout_ms",
    ] {
        let top = &format!("{name} = 0");
        refused_at_start(&config_text(FACILITATOR, UPSTREAM, top, ROUTES), "0");
    }
    let text = config_text(FACILITATOR, UPSTREAM, "canary = 1", ROUTES);
    refused_at_start(&text, "line ");
    let good = config_text(FACILITATOR, UPSTREAM, "", ROUTES);
    refused_at_start(&good.replace(KEY_ID, "Canary_id"), "key_id");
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
        "X-Override-URL",
        "X-Original-Host",
        "X-Host",
        "Proxy-Authenticate",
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

/// A connection to the proxy with these bytes written on it.
fn connect(address: SocketAddr, bytes: &[u8]) -> TcpStream {
    let mut stream = TcpStream::connect(address).unwrap();
    stream.write_all(bytes).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(20)))
        .unwrap();
    stream
}

/// What arrives until the proxy closes.
fn read_all(mut stream: TcpStream) -> Vec<u8> {
    let mut all = Vec::new();
    let _ = stream.read_to_end(&mut all);
    all
}

fn status_of(answer: &[u8]) -> &str {
    std::str::from_utf8(answer.get(..12).unwrap_or_default()).unwrap()
}

fn paid_get() -> Vec<u8> {
    raw("GET", "/paid", &[&support::proof()], b"")
}

fn slow_verify(proxy: &Proxy, millis: u64) {
    *proxy.facilitator.verify.lock().unwrap() =
        Reply::json(&served()).after(Duration::from_millis(millis));
}

/// An address nothing listens on.
fn closed_address() -> SocketAddr {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.local_addr().unwrap()
}

#[test]
fn many_idle_connections_do_not_fail_a_paid_request() {
    let few_files = ["prlimit", "--nofile=64:64"];
    let proxy = Proxy::spawn(&few_files, None, "max_in_flight = 4", ROUTES);
    slow_verify(&proxy, 1000);
    let buyer = connect(proxy.address, &paid_get());
    proxy.facilitator.wait(1);
    let idle: Vec<_> = (0..100).map(|_| connect(proxy.address, b"")).collect();
    let answer = read_all(buyer);
    assert_eq!(status_of(&answer), "HTTP/1.1 200");
    drop(idle);
}

#[test]
fn nothing_is_asked_when_the_upstream_cannot_be_reached() {
    let proxy = Proxy::spawn(&[], Some(closed_address()), "", ROUTES);
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(response.status, 503);
    assert_eq!(response.body, b"the shop cannot be reached\n");
    assert!(response.all("payment-response").is_empty());
    assert!(proxy.facilitator.calls().is_empty());
}

#[test]
fn an_upstream_that_closes_an_idle_connection_is_dialled_again() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        let (first, _) = listener.accept().unwrap();
        std::thread::sleep(Duration::from_millis(100));
        drop(first);
        let (mut second, _) = listener.accept().unwrap();
        let mut request = [0; 1024];
        assert!(second.read(&mut request).unwrap() > 0);
        let answer = b"HTTP/1.1 200 X\r\ncontent-length: 2\r\n\r\nok";
        second.write_all(answer).unwrap();
    });
    let proxy = Proxy::spawn(&[], Some(address), "", ROUTES);
    slow_verify(&proxy, 600);
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!((response.status, &response.body[..]), (200, &b"ok"[..]));
}

#[test]
fn connections_over_the_cap_wait() {
    let proxy = Proxy::with("max_connections = 2\nheader_timeout_ms = 20000", ROUTES);
    let first = connect(proxy.address, b"");
    let _second = connect(proxy.address, b"");
    let mut third = connect(proxy.address, &raw("GET", "/paid", &[], b""));
    third
        .set_read_timeout(Some(Duration::from_millis(700)))
        .unwrap();
    let mut byte = [0; 1];
    assert!(third.read(&mut byte).is_err(), "answered over the cap");
    drop(first);
    third
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    assert_eq!(status_of(&read_all(third)), "HTTP/1.1 402");
}

#[test]
fn a_low_limit_of_open_files_lowers_the_connections_held() {
    // 64 files leave 24 connections beside 4 requests in flight.
    let few_files = ["prlimit", "--nofile=64:64"];
    let top = "max_in_flight = 4\nheader_timeout_ms = 20000";
    let proxy = Proxy::spawn(&few_files, None, top, ROUTES);
    let mut idle: Vec<_> = (0..23).map(|_| connect(proxy.address, b"")).collect();
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    idle.push(connect(proxy.address, b""));
    let mut over = connect(proxy.address, &raw("GET", "/paid", &[], b""));
    over.set_read_timeout(Some(Duration::from_millis(700)))
        .unwrap();
    let mut byte = [0; 1];
    assert!(over.read(&mut byte).is_err(), "answered over the cap");
    drop(idle);
    over.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    assert_eq!(status_of(&read_all(over)), "HTTP/1.1 402");
}

/// One connection that asks for a path with no route again and again, for as long as it can.
fn keep_asking(address: SocketAddr) -> std::thread::JoinHandle<()> {
    let request = format!("GET /nothing HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
    let mut stream = connect(address, request.as_bytes());
    std::thread::spawn(move || {
        let until = Instant::now() + Duration::from_secs(12);
        let mut answer = [0; 1024];
        while Instant::now() < until && stream.read(&mut answer).is_ok_and(|n| n > 0) {
            std::thread::sleep(Duration::from_millis(200));
            if stream.write_all(request.as_bytes()).is_err() {
                return;
            }
        }
    })
}

#[test]
fn a_client_cannot_keep_its_slot_by_asking_again() {
    let top = "max_connections = 2\nconnection_timeout_ms = 1000";
    let proxy = Proxy::with(top, ROUTES);
    let holders = [keep_asking(proxy.address), keep_asking(proxy.address)];
    let started = Instant::now();
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    assert!(started.elapsed() < Duration::from_secs(6));
    for holder in holders {
        holder.join().unwrap();
    }
}

#[test]
fn a_connection_past_its_time_still_gets_the_answer_in_progress() {
    let proxy = Proxy::with("connection_timeout_ms = 300", ROUTES);
    slow_verify(&proxy, 1000);
    let proof = support::proof();
    // It does not ask to be closed: the proxy does that once the answer is sent.
    let request = format!("GET /paid HTTP/1.1\r\nHost: {HOST}\r\n{proof}\r\n\r\n");
    let started = Instant::now();
    let answer = read_all(connect(proxy.address, request.as_bytes()));
    assert!(started.elapsed() < Duration::from_secs(5));
    assert_eq!(status_of(&answer), "HTTP/1.1 200");
    assert!(answer.ends_with(b"the goods"));
}

#[test]
fn a_paid_answer_arrives_whole_on_a_connection_past_its_time() {
    // A large answer taken at once, and a smaller one, which the system holds whole, taken only
    // after the proxy has stopped reading.
    for (size, wait) in [(4 * 1024 * 1024, 0), (1024 * 1024, 4)] {
        let proxy = Proxy::with("connection_timeout_ms = 300", ROUTES);
        *proxy.upstream.reply.lock().unwrap() = Reply::of(200, &vec![b'a'; size]);
        slow_verify(&proxy, 1000);
        let proof = support::proof();
        let request = format!("GET /paid HTTP/1.1\r\nHost: {HOST}\r\n{proof}\r\n\r\n");
        let mut stream = connect(proxy.address, request.as_bytes());
        proxy.facilitator.wait(1);
        // A request more, sent while the first is in progress.
        let second = format!("GET /nothing HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
        stream.write_all(second.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_secs(wait));
        let answer = read_all(stream);
        assert_eq!(status_of(&answer), "HTTP/1.1 200");
        let head = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        assert_eq!(answer.len() - head - 4, size, "read after {wait}s");
    }
}

#[test]
fn what_a_client_sends_after_its_answer_does_not_cut_it() {
    let proxy = Proxy::start();
    let size = 1024 * 1024;
    *proxy.upstream.reply.lock().unwrap() = Reply::of(200, &vec![b'a'; size]);
    let mut stream = connect(proxy.address, &paid_get());
    // Sends a while apart, all after the proxy has closed its side.
    for _ in 0..12 {
        std::thread::sleep(Duration::from_millis(100));
        // A proxy that has let go may fail the write: the length below tells.
        let _ = stream.write_all(b"a");
    }
    std::thread::sleep(Duration::from_secs(3));
    let answer = read_all(stream);
    assert_eq!(status_of(&answer), "HTTP/1.1 200");
    let head = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    assert_eq!(answer.len() - head - 4, size);
}

#[test]
fn a_client_that_never_closes_gives_its_place_back() {
    let proxy = Proxy::with("max_connections = 1", ROUTES);
    // Answered and closed by the proxy, and kept open by the client.
    let _first = connect(proxy.address, &raw("GET", "/paid", &[], b""));
    let started = Instant::now();
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    assert!(started.elapsed() < Duration::from_secs(6));
}

#[test]
fn a_client_that_keeps_sending_after_its_answer_gives_its_place_back() {
    let proxy = Proxy::with("max_connections = 1", ROUTES);
    let mut first = connect(proxy.address, &raw("GET", "/paid", &[], b""));
    // Each send comes well before the proxy stops reading, counted from the send before it.
    let sender = std::thread::spawn(move || {
        for _ in 0..80 {
            std::thread::sleep(Duration::from_millis(100));
            if first.write_all(b"a").is_err() {
                return;
            }
        }
    });
    let started = Instant::now();
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    assert!(started.elapsed() < Duration::from_secs(6));
    sender.join().unwrap();
}

#[test]
fn a_client_that_closed_its_side_gives_its_place_back_at_once() {
    let proxy = Proxy::with("max_connections = 1", ROUTES);
    let first = connect(proxy.address, &raw("GET", "/paid", &[], b""));
    first.shutdown(Shutdown::Write).unwrap();
    let started = Instant::now();
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    // Well under the time a client still sending is read for.
    assert!(started.elapsed() < Duration::from_secs(1));
}

#[test]
fn a_start_with_too_few_open_files_is_refused() {
    let text = config_text(FACILITATOR, UPSTREAM, "", ROUTES);
    let (_dir, config) = configured(&text);
    let wrapper = ["20", "prlimit", "--nofile=64:64"];
    let out = Command::new("timeout")
        .args(wrapper)
        .arg(env!("CARGO_BIN_EXE_merchant"))
        .args(["serve", "--config"])
        .arg(config)
        .output()
        .unwrap();
    let all = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{all}");
    assert!(all.contains("open files"), "{all}");
}

#[test]
fn a_request_still_arriving_is_not_counted_in_flight() {
    let proxy = Proxy::with("max_in_flight = 2", ROUTES);
    let head = format!("POST /paid HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: 10\r\n\r\na");
    let slow: Vec<_> = (0..4)
        .map(|_| connect(proxy.address, head.as_bytes()))
        .collect();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    drop(slow);
}

/// A paid `POST` of `length` bytes of which all but the last have arrived.
fn stalled_post(address: SocketAddr, length: usize) -> TcpStream {
    let mut head = raw("POST", "/paid", &[&support::proof()], b"");
    head.truncate(head.len() - 2);
    head.extend(format!("Content-Length: {length}\r\n\r\n").bytes());
    head.extend(vec![b'a'; length - 1]);
    connect(address, &head)
}

#[test]
fn bodies_still_arriving_hold_at_most_their_budget() {
    // Two requests in flight and a route of 64 bytes: 128 bytes of bodies are held at most.
    let proxy = Proxy::with("max_in_flight = 2", ROUTES);
    let body = [b'a'; 64];
    let slow: Vec<_> = (0..2).map(|_| stalled_post(proxy.address, 64)).collect();
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.pay("POST", "/paid", &body).status, 503);
    assert!(proxy.facilitator.calls().is_empty());
    // A request with no body holds none of it.
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    // What a client that left had sent is given back.
    drop(slow);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.pay("POST", "/paid", &body).status, 200);
}

#[test]
fn the_budget_is_sized_for_the_largest_body_of_the_routes() {
    // A route of 64 bytes and, after it, one of 16.
    let small = "\n[[route]]\nmethod = \"POST\"\npath = \"/small\"\namount_zat = 100000\n\
                 body = \"bytes\"\nmax_body_bytes = 16\n";
    let proxy = Proxy::with("max_in_flight = 2", &format!("{ROUTES}{small}"));
    let _slow = stalled_post(proxy.address, 64);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.pay("POST", "/paid", &[b'a'; 64]).status, 200);
    // With two such bodies, 126 of the 128 bytes are held: the routes added up would leave more.
    let _second = stalled_post(proxy.address, 64);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.pay("POST", "/small", &[b'a'; 16]).status, 503);
}

#[test]
fn a_body_is_held_until_its_request_is_answered() {
    let proxy = Proxy::with("max_in_flight = 2", ROUTES);
    let body = [b'a'; 64];
    slow_verify(&proxy, 1500);
    let paid = raw("POST", "/paid", &[&support::proof()], &body);
    let checked = connect(proxy.address, &paid);
    proxy.facilitator.wait(1);
    let _slow = stalled_post(proxy.address, 64);
    std::thread::sleep(Duration::from_millis(300));
    // 64 bytes being checked and 63 arriving leave one byte of the 128.
    assert_eq!(proxy.pay("POST", "/paid", b"ab").status, 503);
    assert_eq!(status_of(&read_all(checked)), "HTTP/1.1 200");
    assert_eq!(proxy.pay("POST", "/paid", &body).status, 200);
}

#[test]
fn get_head_options_and_delete_take_no_body_unless_the_route_says_so() {
    let routes: String = ["GET", "HEAD", "OPTIONS", "DELETE"]
        .iter()
        .map(|method| {
            format!(
                "[[route]]\nmethod = \"{method}\"\npath = \"/paid\"\namount_zat = 100000\n\
                 body = \"bytes\"\n"
            )
        })
        .collect();
    let proxy = Proxy::with("", &routes);
    let inside = b"GET /expensive HTTP/1.1\r\nHost: shop.example\r\n\r\n";
    for method in ["GET", "HEAD", "OPTIONS", "DELETE"] {
        assert_eq!(proxy.pay(method, "/paid", inside).status, 400, "{method}");
        let chunked = format!(
            "{method} /paid HTTP/1.1\r\nHost: {HOST}\r\nConnection: close\r\n\
             Transfer-Encoding: chunked\r\n\r\n1\r\na\r\n0\r\n\r\n"
        );
        assert_eq!(proxy.send(chunked.as_bytes()).status, 400, "{method}");
    }
    assert!(proxy.facilitator.calls().is_empty());
    assert_eq!(proxy.upstream.log.count(), 0);

    // A route that says it takes a body gets it, one request to the connection.
    let routes = routes.replace("body = \"bytes\"", "body = \"bytes\"\nmax_body_bytes = 100");
    let proxy = Proxy::with("", &routes);
    assert_eq!(proxy.pay("GET", "/paid", inside).status, 200);
    assert_eq!(proxy.upstream.log.all()[0].header("connection"), "close");
}

/// `serve` given this configuration file stops, saying `why`.
fn refused_file(config: &Path, why: &str) {
    let out = Command::new("timeout")
        .arg("20")
        .arg(env!("CARGO_BIN_EXE_merchant"))
        .args(["serve", "--config"])
        .arg(config)
        .output()
        .unwrap();
    let all = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{why}: {all}");
    assert!(all.contains(why), "{why}: {all}");
    assert!(!all.contains(KEY), "{all}");
}

fn set_mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
}

#[test]
fn serve_refuses_a_configuration_others_may_change() {
    let text = config_text(FACILITATOR, UPSTREAM, "", ROUTES);
    for mode in [0o620, 0o602, 0o666] {
        let (_dir, config) = configured(&text);
        set_mode(&config, mode);
        refused_file(&config, "may be changed by others");
    }
    let (dir, config) = configured(&text);
    refused_file(dir.path(), "not a regular file");
    set_mode(dir.path(), 0o777);
    refused_file(&config, "others may rename");

    // The key file alone in a folder others may change.
    let (dir, config) = configured(&text);
    let open = dir.path().join("open");
    std::fs::create_dir(&open).unwrap();
    std::fs::rename(dir.path().join("api.key"), open.join("api.key")).unwrap();
    set_mode(&open, 0o777);
    let written = std::fs::read_to_string(&config).unwrap();
    let moved = written.replace("/api.key", "/open/api.key");
    std::fs::write(&config, &moved).unwrap();
    refused_file(&config, "others may rename");

    // A link, in a folder others may change, to each of the two files.
    set_mode(&open, 0o700);
    let shared = dir.path().join("shared");
    std::fs::create_dir(&shared).unwrap();
    std::os::unix::fs::symlink(&open, shared.join("keys")).unwrap();
    std::os::unix::fs::symlink(&config, shared.join("merchant.toml")).unwrap();
    set_mode(&shared, 0o777);
    refused_file(&shared.join("merchant.toml"), "others may rename");
    let linked = moved.replace("/open/api.key", "/shared/keys/api.key");
    std::fs::write(&config, linked).unwrap();
    refused_file(&config, "others may rename");

    // The reverse: a link in a private folder into a folder others may change.
    set_mode(&shared, 0o700);
    set_mode(&open, 0o777);
    refused_file(&config, "others may rename");

    // Opening a pipe nobody writes must not wait.
    let pipe = dir.path().join("pipe.toml");
    assert!(Command::new("mkfifo")
        .arg(&pipe)
        .status()
        .unwrap()
        .success());
    refused_file(&pipe, "not a regular file");
}

#[test]
fn no_cache_header_of_the_upstream_reaches_the_client() {
    let names = [
        "CDN-Cache-Control",
        "Cloudflare-CDN-Cache-Control",
        "Vendor-CDN-Cache-Control",
        "Surrogate-Control",
        "X-Accel-Expires",
        "X-Accel-Redirect",
        "Expires",
        "Age",
        "Edge-Control",
        "Akamai-Cache-Control",
        "X-LiteSpeed-Cache-Control",
        "X-LiteSpeed-Cache",
        "Fastly-Surrogate-Control",
        "Varnish-Cache-Control",
        "X-Cache-Control",
        "Surrogate-Key",
        "Cache-Tag",
        "Pragma",
        "X-Sendfile",
        "X-Lighttpd-Send-File",
        "X-Reproxy-URL",
        // A name nobody has thought of yet.
        "X-Some-Later-Cache",
    ];
    let proxy = Proxy::start();
    let reply = names.iter().fold(Reply::of(200, b"x"), |reply, name| {
        reply.header(name, "max-age=3600")
    });
    *proxy.upstream.reply.lock().unwrap() = reply;
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(response.status, 200);
    for name in names {
        assert!(response.all(name).is_empty(), "{name}");
    }
    assert_eq!(response.header("cache-control"), "no-store");
}

#[test]
fn the_headers_that_describe_an_answer_reach_the_client() {
    let proxy = Proxy::start();
    let kept = [
        ("Accept-Ranges", "bytes"),
        ("Access-Control-Allow-Credentials", "true"),
        ("Access-Control-Allow-Origin", "https://shop.example"),
        ("Access-Control-Expose-Headers", "etag"),
        ("Allow", "GET"),
        ("Content-Disposition", "attachment"),
        ("Content-Encoding", "identity"),
        ("Content-Language", "en"),
        ("Content-Range", "bytes 0-0/1"),
        ("Content-Security-Policy", "default-src 'none'"),
        ("Content-Type", "text/plain"),
        ("ETag", "\"v1\""),
        ("Last-Modified", "Thu, 01 Jan 2026 00:00:00 GMT"),
        ("Link", "</a>; rel=next"),
        ("Location", "/elsewhere"),
        ("Referrer-Policy", "no-referrer"),
        ("Retry-After", "1"),
        ("Strict-Transport-Security", "max-age=1"),
        ("Vary", "Accept"),
        ("WWW-Authenticate", "Basic"),
        ("X-Content-Type-Options", "nosniff"),
        ("X-Frame-Options", "DENY"),
    ];
    let reply = kept
        .iter()
        .fold(Reply::of(200, b"x"), |reply, (name, value)| {
            reply.header(name, value)
        });
    let cookies = reply
        .header("Set-Cookie", "a=1")
        .header("Set-Cookie", "b=2");
    *proxy.upstream.reply.lock().unwrap() = cookies;
    let response = proxy.pay("GET", "/paid", b"");
    for (name, value) in kept {
        assert_eq!(response.header(name), value, "{name}");
    }
    assert_eq!(response.all("set-cookie"), ["a=1", "b=2"]);
}

#[test]
fn verify_calls_over_their_cap_are_503_with_no_call() {
    let proxy = Proxy::with("max_verifies_per_second = 2", ROUTES);
    let statuses: Vec<_> = (0..4)
        .map(|_| proxy.pay("GET", "/paid", b"").status)
        .collect();
    assert_eq!(statuses, [200, 200, 503, 503]);
    assert_eq!(proxy.facilitator.calls().len(), 2);
    // Invoices are counted apart.
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(proxy.pay("GET", "/paid", b"").status, 200);
}

#[test]
fn a_client_that_does_not_read_is_cut_off() {
    let proxy = Proxy::with("write_timeout_ms = 500", ROUTES);
    let size = 10 * 1024 * 1024;
    *proxy.upstream.reply.lock().unwrap() = Reply::of(200, &vec![b'a'; size]);
    let stream = connect(proxy.address, &paid_get());
    std::thread::sleep(Duration::from_secs(3));
    let got = read_all(stream).len();
    assert!(got > 0 && got < size, "{got}");
    // A client that reads gets all of it.
    assert_eq!(proxy.pay("GET", "/paid", b"").body.len(), size);
}

/// The status line and the head of one answer with no body, on a connection that stays open.
fn read_one_head(stream: &mut TcpStream) -> String {
    let mut all = Vec::new();
    let mut byte = [0; 1];
    while !all.ends_with(b"\r\n\r\n") && stream.read(&mut byte).is_ok_and(|n| n == 1) {
        all.push(byte[0]);
    }
    String::from_utf8(all).unwrap()
}

#[test]
fn the_time_to_take_an_answer_starts_again_with_each_answer() {
    let proxy = Proxy::with("write_timeout_ms = 500", ROUTES);
    let request = format!("GET /nothing HTTP/1.1\r\nHost: {HOST}\r\n\r\n");
    let mut stream = connect(proxy.address, request.as_bytes());
    for _ in 0..2 {
        let head = read_one_head(&mut stream);
        assert!(head.starts_with("HTTP/1.1 404"), "{head}");
        let length = "no such route\n".len();
        stream.read_exact(&mut vec![0; length]).unwrap();
        std::thread::sleep(Duration::from_millis(1200));
        let _ = stream.write_all(request.as_bytes());
    }
    assert!(read_one_head(&mut stream).starts_with("HTTP/1.1 404"));
}

#[test]
fn a_client_that_closes_its_write_side_still_gets_its_answer() {
    let proxy = Proxy::start();
    slow_verify(&proxy, 500);
    let stream = connect(proxy.address, &paid_get());
    stream.shutdown(Shutdown::Write).unwrap();
    let answer = read_all(stream);
    assert_eq!(status_of(&answer), "HTTP/1.1 200");
    assert!(answer.ends_with(b"the goods"));
}

#[test]
fn a_price_or_network_other_than_the_route_is_not_offered() {
    let proxy = Proxy::start();
    for (field, value) in [
        ("amount", "999999"),
        ("amount", "0100000"),
        ("network", "zcash:mainnet"),
    ] {
        let mut answer = invoice();
        answer["challenge"][field] = json!(value);
        *proxy.facilitator.invoices.lock().unwrap() = Reply::json(&answer);
        answer["result"] = json!("not-yet");
        *proxy.facilitator.verify.lock().unwrap() = Reply::json(&answer);
        for response in [proxy.get("/paid", &[]), proxy.pay("GET", "/paid", b"")] {
            assert_eq!(response.status, 503, "{field} {value}");
            assert!(response.all("payment-required").is_empty());
        }
    }
}

#[test]
fn an_invoice_that_has_closed_is_not_offered() {
    let proxy = Proxy::start();
    // Both times are the facilitator's, long before or after the clock of this machine, which decides
    // nothing.
    let far = 100_000_000_000_000_u64;
    for (closes, now, status) in [
        (1000, 999, 402),
        (1000, 1000, 503),
        (1000, 1001, 503),
        (far, far - 1, 402),
        (far, far, 503),
    ] {
        let mut answer = invoice();
        answer["closes_at_ms"] = json!(closes);
        answer["server_time_ms"] = json!(now);
        *proxy.facilitator.invoices.lock().unwrap() = Reply::json(&answer);
        answer["result"] = json!("not-yet");
        *proxy.facilitator.verify.lock().unwrap() = Reply::json(&answer);
        for response in [proxy.get("/paid", &[]), proxy.pay("GET", "/paid", b"")] {
            assert_eq!(response.status, status, "{now} of {closes}");
            let offers = response.all("payment-required").len();
            assert_eq!(offers, usize::from(status == 402), "{now} of {closes}");
        }
    }
    assert_eq!(proxy.upstream.log.count(), 0);
    let log = proxy.stop();
    let named = log.matches("status=503").count();
    assert_eq!(named, 6, "{log}");
    assert_eq!(
        log.matches("ms facilitator=closed-invoice\n").count(),
        6,
        "{log}"
    );
}

#[test]
fn the_log_names_why_a_facilitator_call_failed() {
    let proxy = Proxy::with("facilitator_timeout_ms = 500", ROUTES);
    let mut other_price = invoice();
    other_price["challenge"]["amount"] = json!("1");
    for reply in [
        Reply::of(401, b"facilitator-canary"),
        Reply::of(200, b"facilitator-canary"),
        Reply::json(&invoice()).after(Duration::from_secs(3)),
        Reply::json(&other_price),
    ] {
        *proxy.facilitator.invoices.lock().unwrap() = reply;
        proxy.get("/paid", &[]);
    }
    let unknown = Reply::json(&json!({ "result": "facilitator-canary" }));
    *proxy.facilitator.verify.lock().unwrap() = unknown;
    proxy.pay("GET", "/paid", b"");
    let log = proxy.stop();
    for why in [
        "status-401",
        "bad-answer",
        "timeout",
        "wrong-price",
        "unknown-answer",
    ] {
        assert!(log.contains(&format!("ms facilitator={why}\n")), "{log}");
    }
    assert!(!log.contains("canary"), "{log}");
}

#[test]
fn the_log_names_a_wrong_price_given_for_a_payment() {
    let proxy = Proxy::start();
    let mut other_price = not_yet();
    other_price["challenge"]["amount"] = json!("1");
    *proxy.facilitator.verify.lock().unwrap() = Reply::json(&other_price);
    assert_eq!(proxy.pay("GET", "/paid", b"").status, 503);
    let log = proxy.stop();
    assert!(log.contains("ms facilitator=wrong-price\n"), "{log}");
}

#[test]
fn the_log_names_the_cause_of_each_503_of_the_proxy() {
    // Each cap at its lowest, one at a time.
    let top = "max_invoices_per_second = 1\nmax_verifies_per_second = 1";
    let proxy = Proxy::with(top, ROUTES);
    proxy.get("/paid", &[]);
    assert_eq!(proxy.get("/paid", &[]).status, 503);
    proxy.pay("GET", "/paid", b"");
    assert_eq!(proxy.pay("GET", "/paid", b"").status, 503);
    let log = proxy.stop();
    for why in ["cap=max_invoices_per_second", "cap=max_verifies_per_second"] {
        assert!(log.contains(&format!("ms {why}\n")), "{why}: {log}");
    }

    let proxy = Proxy::with("max_in_flight = 1", ROUTES);
    slow_verify(&proxy, 1000);
    let first = connect(proxy.address, &paid_get());
    proxy.facilitator.wait(1);
    assert_eq!(proxy.get("/paid", &[]).status, 503);
    read_all(first);
    let _slow = stalled_post(proxy.address, 64);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.pay("POST", "/paid", b"ab").status, 503);
    let log = proxy.stop();
    for why in ["cap=max_in_flight", "cap=body-bytes"] {
        assert!(log.contains(&format!("ms {why}\n")), "{why}: {log}");
    }

    let proxy = Proxy::spawn(&[], Some(closed_address()), "", ROUTES);
    assert_eq!(proxy.pay("GET", "/paid", b"").status, 503);
    let log = proxy.stop();
    assert!(log.contains("ms upstream=unreachable\n"), "{log}");
}

#[test]
fn the_headers_of_one_connection_do_not_come_back_from_the_upstream() {
    let proxy = Proxy::start();
    let dropped = [
        ("Connection", "x-hop, content-language"),
        ("X-Hop", "1"),
        ("Content-Language", "en"),
        ("Keep-Alive", "timeout=5"),
        ("TE", "trailers"),
        ("Trailer", "x-end"),
        ("Upgrade", "websocket"),
        ("Proxy-Authenticate", "Basic"),
        ("Proxy-Anything", "1"),
    ];
    let reply = dropped
        .iter()
        .fold(Reply::of(200, b"x"), |reply, (name, value)| {
            reply.header(name, value)
        });
    *proxy.upstream.reply.lock().unwrap() = reply;
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(response.status, 200);
    for (name, value) in dropped {
        // The proxy writes a `Connection` of its own, which may join values on one line.
        let value = value.split(',').next().unwrap();
        let kept = response.all(name).iter().any(|v| v.contains(value));
        assert!(!kept, "{name}: {:?}", response.all(name));
    }

    let chunked = b"HTTP/1.1 200 X\r\nTransfer-Encoding: chunked\r\n\r\n2\r\nok\r\n0\r\n\r\n";
    *proxy.upstream.reply.lock().unwrap() = Reply::raw(chunked);
    let response = proxy.pay("GET", "/paid", b"");
    assert!(response.all("transfer-encoding").is_empty());
    assert_eq!(response.header("content-length"), "2");
    assert_eq!(response.body, b"ok");
}

#[test]
fn an_upstream_that_switches_protocols_is_a_502() {
    let proxy = Proxy::start();
    let switch = b"HTTP/1.1 101 X\r\nConnection: upgrade\r\nUpgrade: websocket\r\n\r\n";
    *proxy.upstream.reply.lock().unwrap() = Reply::raw(switch);
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(response.status, 502);
    assert_eq!(response.decoded("payment-response")["txid"], TXID);
}

#[test]
fn a_head_answer_keeps_the_length_the_upstream_gave() {
    let routes = ROUTES.replacen("\"GET\"", "\"HEAD\"", 1);
    let proxy = Proxy::with("", &routes);
    let answer = b"HTTP/1.1 200 X\r\nContent-Length: 42\r\n\r\n";
    *proxy.upstream.reply.lock().unwrap() = Reply::raw(answer);
    let response = proxy.pay("HEAD", "/paid", b"");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-length"), "42");
}

#[test]
fn the_length_the_upstream_gave_is_not_passed_on_outside_head() {
    let proxy = Proxy::start();
    // Spelled as the proxy would not spell it, so that whose header arrives can be told.
    let answer = b"HTTP/1.1 200 X\r\nContent-Length: 002\r\n\r\nok";
    *proxy.upstream.reply.lock().unwrap() = Reply::raw(answer);
    let response = proxy.pay("GET", "/paid", b"");
    assert_eq!(response.status, 200);
    assert_eq!(response.header("content-length"), "2");
    assert_eq!(response.body, b"ok");
}

#[test]
fn the_upstream_gets_one_of_each_name_and_the_canonical_host() {
    let routes = ROUTES.replace(
        "max_body_bytes = 64",
        "max_body_bytes = 64\nforward_headers = [\"Accept\", \"X-Order\", \"x-order\"]",
    );
    let proxy = Proxy::with("", &routes);
    let proof = support::proof();
    let raw = format!(
        "POST /paid HTTP/1.1\r\nHost: SHOP.Example.\r\nConnection: close\r\n{proof}\r\n\
         Accept: a\r\nX-Order: 1\r\n\r\n"
    );
    assert_eq!(proxy.send(raw.as_bytes()).status, 200);
    let seen = proxy.upstream.log.all().remove(0);
    assert_eq!(seen.all("accept"), ["a"]);
    assert_eq!(seen.all("x-order"), ["1"]);
    assert_eq!(seen.header("host"), HOST);
}

#[test]
fn a_request_that_stops_part_way_is_ended_at_its_deadline() {
    let proxy = Proxy::with("header_timeout_ms = 500\nbody_timeout_ms = 500", ROUTES);
    let started = Instant::now();
    let head = format!("POST /paid HTTP/1.1\r\nHost: {HOST}\r\nContent-Length: 10\r\n\r\nab");
    let mut stream = connect(proxy.address, head.as_bytes());
    let mut first = [0; 12];
    stream.read_exact(&mut first).unwrap();
    assert_eq!(&first, b"HTTP/1.1 408");
    // A head that never ends: closed with no answer to it.
    read_all(connect(proxy.address, b"GET /paid HTTP/1.1\r\nHo"));
    assert!(started.elapsed() < Duration::from_secs(8));
    assert!(proxy.facilitator.calls().is_empty());
}

#[test]
fn a_head_over_16_kib_is_refused() {
    let proxy = Proxy::start();
    let long = format!("X-Long: {}", "a".repeat(20_000));
    assert_eq!(proxy.get("/paid", &[&long]).status, 431);
    assert!(proxy.facilitator.calls().is_empty());
}

#[test]
fn the_highest_amount_and_a_forwardable_header_start() {
    let routes = ROUTES.replace("amount_zat = 100000", "amount_zat = 2100000000000000");
    Proxy::with("", &routes);
}

const PAGE: &str = "https://pay.example";
const READ_PATH: &str = "/.zenvoy/v1/invoice";
const JSON: &str = "Content-Type: application/json";

fn with_page(more: &str) -> Proxy {
    Proxy::with(&format!("pay_page_origin = \"{PAGE}\"\n{more}"), ROUTES)
}

fn asking(nonce: &str) -> Vec<u8> {
    json!({ "nonce": nonce }).to_string().into_bytes()
}

/// The page asks for the invoice of `NONCE`.
fn read_it(proxy: &Proxy) -> Response {
    proxy.request("POST", READ_PATH, &[JSON], &asking(NONCE))
}

#[test]
fn the_page_gets_what_the_facilitator_answered() {
    let proxy = with_page("");
    let mut review = read_invoice();
    review["state"] = json!("UNDER_REVIEW");
    review["received"] = json!("0");
    review["reason"] = json!("late");
    let mut settled = read_invoice();
    settled["state"] = json!("SETTLED");
    settled["payout_tx"] = json!(format!("0x{}", "cd".repeat(32)));
    // Over: the page shows that, so the times decide nothing here.
    let mut closed = read_invoice();
    closed["server_time_ms"] = json!(3);
    let none = json!({ "result": "none" });
    for answer in [read_invoice(), review, settled, closed, none] {
        *proxy.facilitator.read.lock().unwrap() = Reply::json(&answer);
        let response = read_it(&proxy);
        assert_eq!(response.status, 200, "{answer}");
        assert_eq!(response.header("content-type"), "application/json");
        assert_eq!(response.header("cache-control"), "no-store");
        let body: Value = serde_json::from_slice(&response.body).unwrap();
        assert_eq!(body, answer);
        let call = proxy.facilitator.calls().pop().unwrap();
        assert_eq!(call.line, "POST /v1/invoices/read HTTP/1.1");
        assert_eq!(call.json(), json!({ "nonce": NONCE }));
    }
    assert_eq!(proxy.facilitator.calls().len(), 5);
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn a_read_that_fails_is_a_503_with_no_answer() {
    let proxy = with_page("facilitator_timeout_ms = 500");
    let mut no_state = read_invoice();
    no_state.as_object_mut().unwrap().remove("state");
    let mut listed = read_invoice();
    listed["more"] = json!(["canary"]);
    // An answer from before is none for later: nothing is kept.
    assert_eq!(read_it(&proxy).status, 200);
    for (reply, why) in [
        (
            Reply::of(500, read_invoice().to_string().as_bytes()),
            "status-500",
        ),
        (Reply::of(429, b"canary"), "status-429"),
        (Reply::of(200, b"canary"), "bad-answer"),
        (Reply::json(&no_state), "bad-answer"),
        (Reply::json(&listed), "bad-answer"),
        (
            Reply::json(&json!({ "result": "canary" })),
            "unknown-answer",
        ),
        (
            Reply::json(&read_invoice()).after(Duration::from_secs(3)),
            "timeout",
        ),
    ] {
        let proxy = &proxy;
        *proxy.facilitator.read.lock().unwrap() = reply;
        let response = read_it(proxy);
        assert_eq!(response.status, 503, "{why}");
        assert_eq!(response.body, b"the invoice could not be read\n", "{why}");
        // The page has to see the status to tell a failure from an answer.
        assert_eq!(response.header("access-control-allow-origin"), PAGE);
    }
    let log = proxy.stop();
    let whys: Vec<_> = log
        .lines()
        .filter_map(|l| l.split("facilitator=").nth(1))
        .collect();
    let expected = [
        "status-500",
        "status-429",
        "bad-answer",
        "bad-answer",
        "bad-answer",
        "unknown-answer",
        "timeout",
    ];
    assert_eq!(whys, expected, "{log}");
    assert!(!log.contains("canary"), "{log}");
}

#[test]
fn the_read_route_answers_cors_for_one_origin_only() {
    let proxy = with_page("max_reads_per_second = 4");
    let origins = [
        Some(PAGE),
        Some("https://other.example"),
        Some("null"),
        None,
    ];
    // What one browser is told is what every other one is: the origin of the page, which a browser
    // on any other page takes as a no.
    let told = |response: &Response| {
        assert_eq!(response.header("access-control-allow-origin"), PAGE);
        let credentials = response.all("access-control-allow-credentials");
        assert!(credentials.is_empty(), "{credentials:?}");
    };
    for origin in origins {
        let line = origin.map(|o| format!("Origin: {o}"));
        let mut headers: Vec<&str> = line.as_deref().into_iter().collect();
        headers.push("Access-Control-Request-Method: POST");
        headers.push("Access-Control-Request-Headers: content-type");
        let asked = proxy.request("OPTIONS", READ_PATH, &headers, b"");
        assert_eq!(asked.status, 204, "{origin:?}");
        told(&asked);
        assert_eq!(asked.header("access-control-allow-methods"), "POST");
        assert_eq!(asked.header("access-control-allow-headers"), "content-type");
        assert_eq!(asked.header("cache-control"), "no-store");
        assert!(asked.body.is_empty());
    }
    assert!(proxy.facilitator.calls().is_empty());
    for origin in origins {
        let line = origin.map(|o| format!("Origin: {o}"));
        let mut headers: Vec<&str> = line.as_deref().into_iter().collect();
        headers.push(JSON);
        let read = proxy.request("POST", READ_PATH, &headers, &asking(NONCE));
        assert_eq!(read.status, 200, "{origin:?}");
        told(&read);
    }
    // Over the bucket: refused, and nobody is asked.
    let over = read_it(&proxy);
    assert_eq!(over.status, 503);
    told(&over);
    assert_eq!(proxy.facilitator.calls().len(), 4);
    // No other path answers a browser that asks.
    let other = proxy.request("OPTIONS", "/paid", &[], b"");
    assert_eq!(other.status, 404);
    assert!(other.all("access-control-allow-origin").is_empty());
    assert_eq!(proxy.upstream.log.count(), 0);
    let log = proxy.stop();
    assert!(log.contains("ms cap=max_reads_per_second\n"), "{log}");
}

#[test]
fn reads_invoices_and_verifies_are_counted_apart() {
    let top = "max_reads_per_second = 1\nmax_invoices_per_second = 1\nmax_verifies_per_second = 1";
    let proxy = with_page(top);
    let all = || {
        [
            read_it(&proxy).status,
            proxy.get("/paid", &[]).status,
            proxy.pay("GET", "/paid", b"").status,
        ]
    };
    assert_eq!(all(), [200, 402, 200]);
    assert_eq!(all(), [503, 503, 503]);
    std::thread::sleep(Duration::from_millis(1100));
    assert_eq!(all(), [200, 402, 200]);
}

#[test]
fn a_read_asks_only_for_a_nonce_that_is_one() {
    let proxy = with_page("");
    let long = "a".repeat(64);
    for nonce in ["a", &long[..22], &long] {
        let response = proxy.request("POST", READ_PATH, &[JSON], &asking(nonce));
        assert_eq!(response.status, 200, "{nonce}");
        let call = proxy.facilitator.calls().pop().unwrap();
        assert_eq!(call.json(), json!({ "nonce": nonce }));
    }
    assert_eq!(proxy.facilitator.calls().len(), 3);

    let over = "a".repeat(65);
    let padded = |length: usize| {
        let mut body = asking(NONCE);
        body.resize(length, b' ');
        body
    };
    for body in [
        asking(""),
        asking(&over),
        asking("not+one"),
        b"{}".to_vec(),
        b"not json".to_vec(),
        json!([NONCE]).to_string().into_bytes(),
        json!({ "nonce": NONCE, "txid": TXID })
            .to_string()
            .into_bytes(),
        format!("{{\"nonce\":\"a\",\"nonce\":\"{NONCE}\"}}").into_bytes(),
        Vec::new(),
    ] {
        let response = proxy.request("POST", READ_PATH, &[JSON], &body);
        let text = String::from_utf8_lossy(&body);
        assert_eq!(response.status, 400, "{text}");
        assert_eq!(response.header("access-control-allow-origin"), PAGE);
    }
    let response = proxy.request("POST", READ_PATH, &[JSON], &padded(129));
    assert_eq!(response.status, 413);
    assert_eq!(response.header("access-control-allow-origin"), PAGE);
    assert_eq!(proxy.facilitator.calls().len(), 3);
    let response = proxy.request("POST", READ_PATH, &[JSON], &padded(128));
    assert_eq!(response.status, 200);
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn a_read_is_a_post_of_json_to_exactly_its_path() {
    let proxy = with_page("");
    let body = asking(NONCE);
    let twice = [JSON, JSON];
    // The first three are what a page of any origin may send without asking first.
    for headers in [
        &["Content-Type: text/plain"][..],
        &["Content-Type: application/x-www-form-urlencoded"],
        &[],
        &["Content-Type: application/jsonp"],
        &twice,
    ] {
        let response = proxy.request("POST", READ_PATH, headers, &body);
        assert_eq!(response.status, 415, "{headers:?}");
        assert_eq!(response.header("access-control-allow-origin"), PAGE);
    }
    for method in ["GET", "HEAD", "PUT", "DELETE"] {
        let response = proxy.request(method, READ_PATH, &[JSON], b"");
        assert_eq!(response.status, 405, "{method}");
        assert_eq!(response.header("access-control-allow-origin"), PAGE);
        assert_eq!(response.header("allow"), "POST, OPTIONS");
    }
    let with_query = format!("{READ_PATH}?nonce={NONCE}");
    for path in [&with_query, "/.zenvoy/v1/invoices", "/.ZENVOY/v1/invoice"] {
        let response = proxy.request("POST", path, &[JSON], &body);
        assert_eq!(response.status, 404, "{path}");
    }
    let raw = format!(
        "POST {READ_PATH} HTTP/1.1\r\nHost: other.example\r\nConnection: close\r\n{JSON}\r\n\r\n"
    );
    assert_eq!(proxy.send(raw.as_bytes()).status, 421);
    assert!(proxy.facilitator.calls().is_empty());

    let charset = "content-type: Application/JSON ; charset=utf-8";
    let response = proxy.request("POST", READ_PATH, &[charset], &body);
    assert_eq!(response.status, 200);
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn without_a_page_there_is_no_read_route() {
    let proxy = Proxy::start();
    assert_eq!(read_it(&proxy).status, 404);
    let asked = proxy.request("OPTIONS", READ_PATH, &[], b"");
    assert_eq!(asked.status, 404);
    assert!(asked.all("access-control-allow-origin").is_empty());
    assert!(proxy.facilitator.calls().is_empty());
    assert_eq!(proxy.upstream.log.count(), 0);
}

#[test]
fn the_nonce_is_in_no_target_and_no_log() {
    let proxy = with_page("facilitator_timeout_ms = 500");
    let mut answer = read_invoice();
    answer["key_of_the_shop"] = json!(KEY);
    let mut calls = Vec::new();
    for reply in [
        Reply::json(&answer),
        Reply::json(&json!({ "result": "none" })),
        Reply::of(500, NONCE.as_bytes()),
        Reply::of(200, NONCE.as_bytes()),
    ] {
        *proxy.facilitator.read.lock().unwrap() = reply;
        let response = read_it(&proxy);
        let mut shown = String::from_utf8(response.body).unwrap();
        for (name, value) in response.headers {
            shown.push_str(&format!("{name}: {value}\n"));
        }
        calls = proxy.facilitator.calls();
        let mac = calls.last().unwrap().header("zenvoy-mac");
        for secret in [KEY, KEY_ID, mac] {
            assert!(!shown.contains(secret), "{shown}");
        }
    }
    assert_eq!(calls.len(), 4);
    for call in &calls {
        assert_eq!(call.target(), "/v1/invoices/read");
        assert!(call.headers.iter().all(|(_, v)| !v.contains(NONCE)));
    }
    let mut log = proxy.stop();
    assert_eq!(log.matches("- route=- status=").count(), 4, "{log}");

    // Nor in the line of a read that is refused here: by its body, by its type and by either cap.
    let proxy = with_page("max_reads_per_second = 1\nmax_in_flight = 1");
    let more = json!({ "nonce": NONCE, "a": 1 }).to_string();
    let refused = proxy.request("POST", READ_PATH, &[JSON], more.as_bytes());
    assert_eq!(refused.status, 400);
    let text = "Content-Type: text/plain";
    let refused = proxy.request("POST", READ_PATH, &[text], &asking(NONCE));
    assert_eq!(refused.status, 415);
    let slow = Reply::json(&read_invoice()).after(Duration::from_millis(300));
    *proxy.facilitator.read.lock().unwrap() = slow;
    let request = raw("POST", READ_PATH, &[JSON], &asking(NONCE));
    let first = connect(proxy.address, &request);
    proxy.facilitator.wait(1);
    assert_eq!(read_it(&proxy).status, 503);
    assert_eq!(status_of(&read_all(first)), "HTTP/1.1 200");
    assert_eq!(read_it(&proxy).status, 503);
    let refusals = proxy.stop();
    for line in [
        "status=400",
        "status=415",
        "cap=max_in_flight",
        "cap=max_reads_per_second",
    ] {
        assert_eq!(refusals.matches(line).count(), 1, "{line} in {refusals}");
    }
    log.push_str(&refusals);
    let key = "ab".repeat(32);
    for secret in [NONCE, KEY, KEY_ID, "utest1canarypayee", &key, "/.zenvoy"] {
        assert!(!log.contains(secret), "{secret} in {log}");
    }
}

#[test]
fn reads_work_when_no_route_takes_a_body_or_bodies_fill_their_budget() {
    let get_only = ROUTES
        .split("\n[[route]]\nmethod = \"POST\"")
        .next()
        .unwrap();
    let proxy = Proxy::with(&format!("pay_page_origin = \"{PAGE}\""), get_only);
    assert_eq!(read_it(&proxy).status, 200);

    // One request in flight, so one body of the largest route is all that is held for the routes.
    let proxy = with_page("max_in_flight = 1");
    let _slow = stalled_post(proxy.address, 64);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(proxy.pay("POST", "/paid", b"ab").status, 503);
    assert_eq!(read_it(&proxy).status, 200);

    // Nor do the bodies of other pages that never end: each client has room for one, and none is in
    // flight before it is whole.
    let proxy = with_page("max_in_flight = 1");
    let mut head = raw("POST", READ_PATH, &[JSON], b"");
    head.truncate(head.len() - 2);
    head.extend(b"Content-Length: 128\r\n\r\n");
    head.extend([b' '; 127]);
    let _slow = [connect(proxy.address, &head), connect(proxy.address, &head)];
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(read_it(&proxy).status, 200);
}

#[test]
fn a_read_counts_among_the_requests_in_flight() {
    let proxy = with_page("max_in_flight = 1");
    let slow = Reply::json(&read_invoice()).after(Duration::from_millis(700));
    *proxy.facilitator.read.lock().unwrap() = slow;
    let first = connect(
        proxy.address,
        &raw("POST", READ_PATH, &[JSON], &asking(NONCE)),
    );
    proxy.facilitator.wait(1);
    // The one place is taken for the others too, not only for reads.
    assert_eq!(proxy.get("/paid", &[]).status, 503);
    let second = read_it(&proxy);
    assert_eq!(second.status, 503);
    assert_eq!(second.header("access-control-allow-origin"), PAGE);
    assert_eq!(status_of(&read_all(first)), "HTTP/1.1 200");
    assert_eq!(proxy.facilitator.calls().len(), 1);
    assert_eq!(proxy.get("/paid", &[]).status, 402);
}

#[test]
fn reads_leave_half_of_the_requests_in_flight_to_the_buyers() {
    let proxy = with_page("max_in_flight = 4");
    let slow = Reply::json(&read_invoice()).after(Duration::from_millis(1500));
    *proxy.facilitator.read.lock().unwrap() = slow;
    let request = raw("POST", READ_PATH, &[JSON], &asking(NONCE));
    let two = [(); 2].map(|()| connect(proxy.address, &request));
    proxy.facilitator.wait(2);
    assert_eq!(read_it(&proxy).status, 503);
    assert_eq!(proxy.get("/paid", &[]).status, 402);
    for read in two {
        assert_eq!(status_of(&read_all(read)), "HTTP/1.1 200");
    }
    // Both shares are given back.
    *proxy.facilitator.read.lock().unwrap() = Reply::json(&read_invoice());
    assert_eq!(read_it(&proxy).status, 200);
    assert!(proxy.stop().contains("cap=max_in_flight"));
}

#[test]
fn a_page_origin_is_one_as_a_browser_writes_it() {
    for origin in [
        "*",
        "null",
        "",
        "canary.example",
        "http://canary.example",
        "http://localhost:4173",
        "https://canary.example/",
        "https://canary.example/pay",
        "https://Canary.example",
        "https://canary.example:443",
        "https://canary.example:0443",
        "https://canary.example:0",
        "https://canary.example:65536",
        "https://canary.example:",
        "https://canary.example.",
        "https://10.0.0.1",
        "http://127.0.0.1:80",
        "http://127.0.0.1:+81",
        "http://::1",
        "http://[0::1]:4173",
        "https://",
        "https://user@canary.example",
        "https://canary.example?a=1",
        "https://a.example, https://canary.example",
        "https://*.canary.example",
        "ftp://127.0.0.1",
    ] {
        let top = format!("pay_page_origin = \"{origin}\"");
        let text = config_text(FACILITATOR, UPSTREAM, &top, ROUTES);
        refused_at_start(&text, "pay_page_origin");
    }
    for origin in [
        "https://pay.example:8443",
        "https://pay.example:80",
        "http://127.0.0.1:4173",
        "http://[::1]",
        "http://[::1]:4173",
    ] {
        let proxy = Proxy::with(&format!("pay_page_origin = \"{origin}\""), ROUTES);
        let response = read_it(&proxy);
        assert_eq!(response.header("access-control-allow-origin"), origin);
    }
}
