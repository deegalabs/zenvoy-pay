import assert from "node:assert/strict";
import { test } from "node:test";
import { setImmediate } from "node:timers/promises";
import { HttpInvoiceSource, InvalidAnswer, InvalidInvoice } from "../core/invoice-source.ts";
import { pageAddress } from "../core/page-address.ts";
import { registry } from "../core/registry.ts";
import { sampleAddress, sampleNonce } from "../hosted/fake-source.ts";
import example from "../../spec/vectors/x402/accept-spec-example.json" with { type: "json" };
import { answer } from "./shop.ts";

const shop = { name: "Test Shop", origin: "https://shop.example", address: sampleAddress };
const shops = registry({ shop });
const source = new HttpInvoiceSource(shops.get("shop")!);

test("the registry accepts only exact HTTPS origins or development loopback", () => {
  assert.equal(registry().size, 0);
  for (const origin of ["http://localhost", "http://127.0.0.1:8080"]) {
    assert.throws(() => registry({ shop: { ...shop, origin } }));
    assert.equal(registry({ shop: { ...shop, origin } }, true).get("shop")!.origin, origin);
  }
  for (const origin of ["http://example.com", "http://localhost.example", "http://127.1", "http://[::1]",
    "https://shop.example/", "https://user@shop.example", "https://shop.example?x", "https://shop.example/#x",
    "https://shop.example/path", "file:///tmp", "https://*.example", "https://a;style-src"]) {
    assert.throws(() => registry({ shop: { ...shop, origin } }, true));
  }
  assert.throws(() => registry({ shop: { ...shop, address: "u1mainnet" } }));
});

test("the registry refuses a bracketed IP even over HTTPS", () => {
  assert.throws(() => registry({ shop: { ...shop, origin: "https://[::1]" } }));
});

const other = { name: "Other Shop", origin: "https://other.example", address: example.body.accepts[0].payTo };
for (const [field, id, entry] of [
  ["id", "shop", other],
  ["origin", "other", { ...other, origin: shop.origin }],
  ["address", "other", { ...other, address: shop.address }],
  ["name", "other", { ...other, name: shop.name.toUpperCase() }],
  ["name with outer spaces", "other", { ...other, name: "test shop " }],
] as const) {
  test("the registry refuses a repeated " + field, () => {
    assert.equal(registry([["shop", shop], ["other", other]]).size, 2);
    assert.throws(() => registry([["shop", shop], [id, entry]]));
  });
}

test("page address keeps the path and query byte for byte and checks nonce boundaries", () => {
  const target = "/a/../caf%C3%A9?a=1&b=%2f&a=2";
  const url = (nonce: string) => "#1.shop." + nonce + "." + Buffer.from(target).toString("base64url");
  for (const size of [1, 22, 64]) {
    const nonce = "_".repeat(size);
    assert.deepEqual(pageAddress(url(nonce), shops), { nonce, target, merchantId: "shop", merchant: shops.get("shop") });
  }
  for (const nonce of ["", "-".repeat(65), "x!"]) assert.equal(pageAddress(url(nonce), shops), null);
});

for (const [kind, target] of [["space", "/a b"], ["non-ASCII", "/café"], ["backslash", "/a\\b"]]) {
  test("page address refuses " + kind + " in the target", () => {
    const hash = "#1.shop.N." + Buffer.from(target).toString("base64url");
    assert.equal(pageAddress(hash, shops), null);
  });
}

test("the sole request is a credential-free POST of the nonce to the registered origin", async t => {
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json({ result: "none", future: 1 }));
  for (const bad of ["", "N".repeat(65), "N!"]) await assert.rejects(source.get(bad));
  assert.equal(fetch.mock.callCount(), 0);
  for (const nonce of ["n", "N".repeat(22), "_".repeat(64)]) {
    assert.equal(await source.get(nonce), null);
    const [url, init] = fetch.mock.calls.at(-1)!.arguments;
    assert.equal(url, "https://shop.example/.zenvoy/v1/invoice");
    const { signal, ...sent } = init;
    assert.ok(signal instanceof AbortSignal);
    assert.deepEqual(sent, {
      method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ nonce }),
      cache: "no-store", credentials: "omit", redirect: "error", referrerPolicy: "no-referrer",
    });
    assert.doesNotMatch(JSON.stringify(sent), /zenvoy-(?:mac|key-id|timestamp|request-id)|secret|api.key|authorization/i);
  }
});

test("a rejected answer retains UNDERPAID progress but not CREATED", async t => {
  let state: "CREATED" | "UNDERPAID" = "CREATED";
  t.mock.method(globalThis, "fetch", async () => Response.json({ ...answer(state), server_time_ms: -1 }));
  await assert.rejects(source.get(sampleNonce), error => error instanceof InvalidAnswer && error.progress === undefined);
  state = "UNDERPAID";
  await assert.rejects(source.get(sampleNonce), error => error instanceof InvalidAnswer && error.progress === "UNDERPAID");
});

test("response times start at request, extra fields are ignored and large values stay exact", async t => {
  let now = 1;
  t.mock.method(performance, "now", () => now);
  t.mock.method(Date, "now", () => now + 100);
  const body = { ...answer("UNDERPAID"), received: "18446744073709551615",
    future: { value: "ignored" }, memo: "other", merchant: "Other", supportContact: "nobody", resource: "x" };
  t.mock.method(globalThis, "fetch", async () => {
    now = 9000;
    return new Response(JSON.stringify(body), { headers: { "Content-Type": "Application/JSON; charset=UTF-8" } });
  });
  const result = await source.get(sampleNonce);
  assert.equal(result?.state, "UNDERPAID");
  assert.equal(result.receivedZatoshis, 18446744073709551615n);
  assert.equal(result.amountZatoshis, 100000000n);
  assert.equal(result.payoutAmount, 123456789012345678901234n);
  assert.deepEqual(result.requestedAt, { mono: 1, wall: 101 });
  for (const key of ["future", "memo", "merchant", "supportContact", "resource"]) assert.ok(!(key in result));
});

const json = { "Content-Type": "application/json" };
const none = '{"result":"none"}';
for (const [name, response, failed = false] of [
  ["503", () => new Response(none, { status: 503, headers: json }), true],
  ["another success status", () => new Response(none, { status: 201, headers: json }), true],
  ["wrong content type", () => new Response(none, { headers: { "Content-Type": "application/jsonp" } }), true],
  ["oversized streamed body", () => new Response(new ReadableStream({
    start(c) { c.enqueue(new TextEncoder().encode(none)); c.enqueue(new Uint8Array(16384).fill(32)); c.close(); },
  }), { headers: json })],
  ["malformed JSON", () => new Response(none + sampleNonce, { headers: json })],
  ["invalid UTF-8", () => new Response(Buffer.concat([Buffer.from('{"result":"none","x":"'),
    Buffer.from([255]), Buffer.from('"}')]), { headers: json })],
] as const) {
  test("the source rejects " + name + " without quoting the body", async t => {
    t.mock.method(globalThis, "fetch", response);
    await assert.rejects(source.get(sampleNonce), error =>
      error instanceof Error && (error instanceof InvalidInvoice) === !failed && !String(error).includes(sampleNonce));
  });
}

for (const field of ["closes_at_ms", "server_time_ms"] as const) {
  test("the source refuses a fraction in " + field + " even if JSON rounds it away", async t => {
    const base = answer();
    const text = JSON.stringify(base).replace(String(base[field]), base[field] + ".00001");
    assert.deepEqual(JSON.parse(text), base);
    t.mock.method(globalThis, "fetch", async () => new Response(text, { headers: json }));
    await assert.rejects(source.get(sampleNonce), InvalidInvoice);
  });
}

test("only the exact challenge and state-specific fields are accepted", async t => {
  const base = answer();
  let text: string;
  t.mock.method(globalThis, "fetch", async () => new Response(text, { headers: json }));
  const invalid = [
    { result: "maybe" }, { result: "none" }, { state: "constructor" }, { state: "<img>" },
    { invoice_key: "0x" + "A".repeat(64) }, { invoice_key: null }, { invoice_key: undefined },
    { payout_tx: null }, { payout_tx: base.invoice_key }, { state: "SETTLED", payout_tx: null },
    { server_time_ms: "1" }, { closes_at_ms: 1.5 }, { payout_decimals: "18" }, { payout_decimals: 256 },
    { received: "1" }, { reason: "late" }, { state: "UNDERPAID" }, { state: "UNDER_REVIEW", received: "0" },
    { state: "UNDER_REVIEW", reason: "other", received: "1" }, { state: "UNDERPAID", received: null },
    { state: "UNDERPAID", received: "18446744073709551616" }, { future: { list: [] } },
    ...["0", "01", "-1", "1.0", "1e3", "+1", "1 ", "0x1", 1, null].flatMap(value => [
      { payout_amount: value }, { challenge: { ...base.challenge, amount: value } },
      ...(value !== "0" ? [{ state: "UNDERPAID", received: value }] : []),
    ]),
    ...[{ network: "testnet" }, { scheme: "other" }, { asset: "zec" }, { maxTimeoutSeconds: 301 },
      { amount: "2100000000000001" }, { future: true }, { extra: { ...base.challenge.extra, future: true } },
      { extra: { memoBinding: { nonce: sampleNonce, version: 2 } } },
      { extra: { memoBinding: { nonce: sampleNonce, version: 1, future: null } } },
    ].map(change => ({ challenge: { ...base.challenge, ...change } })),
  ];
  for (const change of invalid) {
    text = JSON.stringify({ ...base, ...change });
    await assert.rejects(source.get(sampleNonce), InvalidInvoice, Object.keys(change).join(","));
  }
  for (const malformed of [
    "[]", "null", "42", '{"result":"invoice","resu\\u006ct":"none"}',
    JSON.stringify(base).replace('"amount":', '"amount":"2","amount":'),
    JSON.stringify(base).replace('"nonce":', '"nonce":"x","nonce":'),
    JSON.stringify(base).replace('"version":1', '"version":1.00000000000000001'),
    JSON.stringify(base).replace('"payout_decimals":18', '"payout_decimals":18.00000000000000001'),
  ]) {
    text = malformed;
    await assert.rejects(source.get(sampleNonce), InvalidInvoice);
  }
  text = JSON.stringify({ ...answer("SETTLED"), payout_tx: base.invoice_key });
  assert.equal((await source.get(sampleNonce))?.payoutTx, base.invoice_key);
});

for (const stop of ["timeout", "caller"]) {
  test("the " + stop + " aborts the HTTP read", async t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const caller = new AbortController();
    const fetch = t.mock.method(globalThis, "fetch", (_, { signal }) => new Promise((_, reject) => {
      signal.addEventListener("abort", () => reject(signal.reason));
    }));
    const read = source.get(sampleNonce, caller.signal);
    const signal = fetch.mock.calls[0].arguments[1].signal;
    t.mock.timers.tick(9999);
    assert.equal(signal.aborted, false);
    if (stop === "timeout") t.mock.timers.tick(1);
    else caller.abort();
    await assert.rejects(Promise.race([read, setImmediate()]));
    assert.equal(signal.aborted, true);
  });
}

test("progress requires a complete bounded object", async t => {
  const partial = '{"state":"UNDERPAID"';
  let text: string;
  t.mock.method(globalThis, "fetch", async () => new Response(text, { headers: json }));
  for (text of [partial, '[' + partial + '}]', partial + '}'.padEnd(16384)]) {
    await assert.rejects(source.get(sampleNonce), error =>
      error instanceof InvalidInvoice && (!(error instanceof InvalidAnswer) || !error.progress));
  }
});

test("an array rejects the answer but keeps its progress", async t => {
  let text: string;
  t.mock.method(globalThis, "fetch", async () => new Response(text, { headers: json }));
  for (const [body, progress] of [
    ['{"state":"SETTLED","list":[]}', "SETTLED"],
    ['{"list":[{"state":"SETTLED"}],"state":"UNDERPAID"}', "UNDERPAID"],
    ['{"state":"SETTLED","list":[{}],"state":"CREATED"}', "UNDERPAID"],
    ['{"state":"CREATED","list":[{"received":"1"}]}', undefined],
  ]) {
    text = body!;
    await assert.rejects(source.get(sampleNonce), error => error instanceof InvalidAnswer && error.progress === progress);
  }
});
