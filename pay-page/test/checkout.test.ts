import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { setImmediate } from "node:timers/promises";
import { after, beforeEach, mock, test, type TestContext } from "node:test";
import sharedStates from "../../spec/vectors/states.json" with { type: "json" };
import { HttpInvoiceSource, invoiceMemo, states, type InvoiceSource, type Invoice, type State } from "../core/invoice-source.ts";
import { answer, serveShop } from "./shop.ts";
import { demoOptions } from "../hosted/demo.ts";
import { FakeInvoiceSource, sampleAddress, sampleNonce } from "../hosted/fake-source.ts";
import { noirWallet } from "../wallets/noir.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";

// A small recording DOM exercises the real custom element without a browser dependency.
class ElementStub extends EventTarget {
  tag: string;
  children: (ElementStub | string)[] = [];
  attributes = new Map<string, string>();
  href = "";
  className = "";
  isConnected = true;
  returnValue = "";
  open = false;

  constructor(tag = "zenvoy-checkout") { super(); this.tag = tag; }
  setAttribute(name: string, value: string) { this.attributes.set(name, value); }
  set textContent(text: string) { this.children = [text]; }
  get textContent(): string {
    return this.children.map(node => typeof node === "string" ? node : node.isConnected ? node.textContent : "").join("");
  }
  get innerText() { return this.textContent; }
  get lastElementChild() {
    return this.children.findLast(node => typeof node !== "string" && node.isConnected) ?? null;
  }
  append(...nodes: ElementStub[]) { this.children.push(...nodes); }
  insertBefore(node: ElementStub, before: ElementStub | null) {
    this.children.splice(before ? this.children.indexOf(before) : this.children.length, 0, node);
  }
  prepend(...nodes: ElementStub[]) { this.children.unshift(...nodes); }
  replaceChildren(...nodes: ElementStub[]) { this.children = nodes; }
  contains(node: ElementStub | null): boolean {
    return node === this || this.children.some(child => typeof child !== "string" && child.isConnected && child.contains(node));
  }
  focus() { globals.document.activeElement = this; }
  showModal() { this.open = true; this.querySelector("h2").focus(); }
  close(value = "") { this.open = false; this.returnValue = value; this.dispatchEvent(new Event("close")); }
  remove() { this.isConnected = false; }
  querySelectorAll(selector: string): ElementStub[] {
    return this.children.flatMap(child => {
      if (typeof child === "string" || !child.isConnected) return [];
      const match = selector.startsWith(".") ? child.className.split(" ").includes(selector.slice(1)) : child.tag === selector;
      return [...(match ? [child] : []), ...child.querySelectorAll(selector)];
    });
  }
  querySelector(selector: string) { return this.querySelectorAll(selector)[0]; }
  clickButton(label: string) {
    const button = this.querySelectorAll("button").find(node => node.textContent === label);
    assert.ok(button, label);
    button.dispatchEvent(new Event("click"));
  }
}

// Tests that drive one poll at a time keep the latest callback. Tests of
// elapsed time use the fake clock for every timeout instead.
let poll: () => void;
const visibility = new Set<() => void>();
function setHidden(hidden: boolean) {
  globals.document.hidden = hidden;
  for (const notify of visibility) notify();
}
const local = new Map<string, string>();
const storageListeners = new Set<(event: StorageEvent) => void>();
const marker = (merchant = "") => "zenvoy:pending:" + createHash("sha256").update(merchant + ":" + sampleNonce).digest("hex");
const progressKey = (merchant = "") => marker(merchant).replace(":pending:", ":progress:");
function assertMarked(merchant = "") {
  assert.match(local.get(marker(merchant)) ?? "", /^\d+$/);
}
function storage(data = new Map<string, string>()) {
  return {
    get length() { return data.size; },
    key: (i: number) => [...data.keys()][i] ?? null,
    getItem: (key: string) => data.get(key) ?? null,
    setItem: (key: string, value: string) => data.set(key, value),
    removeItem: (key: string) => data.delete(key),
  };
}
beforeEach(t => {
  // Finish the digest in the same turn as the other test promises.
  t.mock.method(crypto.subtle, "digest", async (name: string, data: Uint8Array) =>
    createHash(name).update(data).digest().buffer);
  globals.window.sessionStorage = storage();
  local.clear();
  storageListeners.clear();
  visibility.clear();
  globals.document.hidden = false;
  poll = () => {};
});
const globals = {
  HTMLElement: ElementStub,
  customElements: { define() {} },
  document: {
    hidden: false,
    addEventListener(name: string, fn: () => void) { if (name === "visibilitychange") visibility.add(fn); },
    removeEventListener(name: string, fn: () => void) { if (name === "visibilitychange") visibility.delete(fn); },
    activeElement: null as ElementStub | null,
    createElement: (tag: string) => new ElementStub(tag),
    createElementNS: (_namespace: string, tag: string) => new ElementStub(tag),
  },
  window: {
    sessionStorage: storage(),
    localStorage: storage(local),
    addEventListener(name: string, fn: (event: StorageEvent) => void) { if (name === "storage") storageListeners.add(fn); },
    removeEventListener(name: string, fn: (event: StorageEvent) => void) { if (name === "storage") storageListeners.delete(fn); },
    requestAnimationFrame(fn: () => void) { queueMicrotask(fn); },
    setTimeout(fn: () => void, delay: number) { if (delay > 1000) poll = fn; },
    clearTimeout() {},
  },
};
Object.assign(globalThis, globals);
after(() => { for (const key of Object.keys(globals)) Reflect.deleteProperty(globalThis, key); });
const { startProduction } = await import("../hosted/start.ts");
const { registry } = await import("../core/registry.ts");
const shop = { name: "Test Shop", address: sampleAddress, origin: "https://shop.example" };
const shops = registry({ shop });
const linkHash = "#1.shop." + sampleNonce + ".Lw";
function hosted() {
  return startProduction(new ElementStub("main"), linkHash, shops)! as unknown as ElementStub;
}
const { ZenvoyCheckout } = await import("../ui/checkout.ts");

function fakeTimers(t: TestContext, now = Date.now(), monotonic = () => Date.now()) {
  t.mock.timers.enable({ apis: ["Date", "setTimeout"], now });
  t.mock.method(performance, "now", monotonic);
  // tick() drains newly scheduled timers too. Bound retries at a frozen deadline.
  const pending = new Set();
  let immediate = 0;
  t.mock.method(globals.window, "setTimeout", (fn: () => void, delay: number) => {
    if (delay === 0) assert.ok(++immediate <= 10, "checkout keeps scheduling zero-delay timers");
    const id = setTimeout(() => {
      pending.delete(id);
      fn();
    }, delay);
    pending.add(id);
    return id;
  });
  t.mock.method(globals.window, "clearTimeout", id => {
    pending.delete(id);
    clearTimeout(id);
  });
  return pending;
}

async function mount(query = "", source?: InvoiceSource) {
  const options = demoOptions(new URLSearchParams(query));
  if (source) options.source = source;
  const encoded: string[] = [];
  options.encoder = uri => {
    encoded.push(uri);
    return { getModuleCount: () => 1, isDark: () => true };
  };
  const checkout = new ZenvoyCheckout();
  checkout.start(options);
  await setImmediate();
  return { view: checkout as unknown as ElementStub, options, encoded };
}

async function nextRead(t: TestContext, calls: () => number, wait: number) {
  const before = calls();
  t.mock.timers.tick(wait - 1);
  assert.equal(calls(), before, "early read before " + wait);
  t.mock.timers.tick(1);
  assert.equal(calls(), before + 1, "one read at " + wait);
  await setImmediate();
}

const receiptText = "Your wallet shows the Zcash payment you made. This shows the payout it caused. The published viewing key does not open payments made here.";

function assertReceipt(view: ElementStub, payout?: string) {
  const details = view.querySelector("details");
  assert.equal(details.querySelector("summary").textContent, "Technical details");
  assert.deepEqual(details.querySelectorAll("dt").map(node => node.textContent), ["MemoCopy memo", "Nonce", "invoiceKey"]);
  assert.deepEqual(details.querySelectorAll("dd").map(node => node.textContent),
    [invoiceMemo(sampleNonce), sampleNonce, answer().invoice_key]);
  assert.equal(details.querySelector("p").textContent, receiptText);
  assert.equal(view.querySelectorAll("a").length, payout ? 1 : 0);
  if (payout) assert.equal(details.querySelector("a")?.href, "https://testnet.bscscan.com/tx/" + payout);
  else assert.doesNotMatch(details.textContent, /BscScan|payout transaction|undefined|null/i);
}

test("from CREATED to SETTLED each read waits for its turn and only settlement shows the receipt", async t => {
  const pending = fakeTimers(t);
  const payout = "0x" + "ab".repeat(32);
  let state: State = "CREATED";
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json({
    ...answer(state), ...(state === "SETTLED" && { payout_tx: payout }),
  }));
  const view = hosted();
  await setImmediate();
  assert.equal(fetch.mock.callCount(), 1);
  for (const [next, wait, title] of [
    ["CREATED", 0, "Scan with your Zcash wallet"], ["SEEN", 3000, "Payment found"],
    ["CONFIRMED", 3000, "Confirmed on Zcash"], ["SETTLING", 10_000, "Paying the shop"],
    ["SETTLED", 10_000, "Payment complete"],
  ] as const) {
    state = next;
    if (wait) await nextRead(t, () => fetch.mock.callCount(), wait);
    assert.equal(view.querySelector("h1").textContent, title);
    assert.doesNotMatch(view.textContent, /Evidence is available|verify-evidence/);
    if (state === "SETTLED") assertReceipt(view, payout);
    else {
      assert.equal(view.querySelector("a"), undefined);
      assert.doesNotMatch(view.textContent, /Technical details|Nonce|invoiceKey|Your wallet shows|viewing key|BscScan/);
      assert.ok(!view.textContent.includes(answer().invoice_key));
    }
  }
  assert.equal(pending.size, 0);
  t.mock.timers.tick(60_000);
  setHidden(true);
  setHidden(false);
  assert.equal(fetch.mock.callCount(), 5);
});

test("a settled receipt without a payout transaction has no link or empty field", async t => {
  fakeTimers(t);
  t.mock.method(globalThis, "fetch", async () => Response.json(answer("SETTLED")));
  const view = hosted();
  await setImmediate();
  assertReceipt(view);
});

test("empty and partial reads wait three seconds, reviews and payout failures wait thirty, final states stop", async t => {
  const pending = fakeTimers(t);
  let body: object = { result: "none" };
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json(body));
  const view = hosted();
  await setImmediate();
  for (const [state, wait] of [
    ["UNDERPAID", 3000], ["UNDER_REVIEW", 3000], ["FAILED_PAYOUT", 30_000], ["PAYOUT_MISMATCH", 30_000],
  ] as const) {
    body = answer(state);
    await nextRead(t, () => fetch.mock.callCount(), wait);
  }
  assert.match(view.textContent, /payout mismatch/);
  assert.equal(pending.size, 0);
  t.mock.timers.tick(60_000);
  assert.equal(fetch.mock.callCount(), 5);
  body = answer("EXPIRED");
  local.clear();
  hosted();
  await setImmediate();
  assert.equal(pending.size, 0);
  t.mock.timers.tick(60_000);
  assert.equal(fetch.mock.callCount(), 6);
});

test("503 and proxy HTML are failed reads, bad or oversized JSON is invalid, and polling recovers", async t => {
  fakeTimers(t);
  const json = { "Content-Type": "application/json" };
  const replies = [
    Response.json(answer(), { status: 503 }),
    new Response("<html>Error</html>", { headers: { "Content-Type": "text/html" } }),
    Response.json({ ...answer(), invoice_key: "bad" }),
    new Response(JSON.stringify(answer()).padEnd(16385), { headers: json }),
    Response.json(answer("SEEN")),
  ];
  const fetch = t.mock.method(globalThis, "fetch", async () => replies.shift());
  const view = hosted();
  await setImmediate();
  for (const title of ["Cannot check invoice status", "Cannot check invoice status",
    "Invalid invoice", "Invalid invoice", "Payment found"]) {
    assert.equal(view.querySelector("h1").textContent, title);
    assert.equal(view.querySelector(".qr"), undefined);
    if (replies.length) {
      t.mock.timers.tick(30_000);
      await setImmediate();
    }
  }
  assert.equal(fetch.mock.callCount(), 5);
});

test("failed reads double the last state's delay up to thirty seconds and a good read resets it", async t => {
  fakeTimers(t);
  let state: State | undefined;
  const source = new FakeInvoiceSource();
  const get = mock.fn(async () => {
    if (!state) throw new Error("offline");
    source.state = state;
    return source.get(sampleNonce);
  });
  await mount("", { get });
  for (const wait of [6000, 12_000, 24_000, 30_000, 30_000]) {
    await nextRead(t, () => get.mock.callCount(), wait);
  }
  state = "SEEN";
  await nextRead(t, () => get.mock.callCount(), 30_000);
  state = "CONFIRMED";
  await nextRead(t, () => get.mock.callCount(), 3000);
  state = undefined;
  await nextRead(t, () => get.mock.callCount(), 10_000);
  state = "CONFIRMED";
  await nextRead(t, () => get.mock.callCount(), 20_000);
  await nextRead(t, () => get.mock.callCount(), 10_000);
});

test("start resets the failure count on the same checkout", async t => {
  fakeTimers(t);
  const get = mock.fn(async () => { throw new Error("offline"); });
  const { view, options } = await mount("", { get });
  (view as unknown as ZenvoyCheckout).start(options);
  await setImmediate();
  assert.equal(get.mock.callCount(), 2);
  await nextRead(t, () => get.mock.callCount(), 6000);
});

test("a none answer resets the retry wait", async t => {
  fakeTimers(t);
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json({ result: "none" }));
  fetch.mock.mockImplementationOnce(async () => new Response(null, { status: 503 }));
  hosted();
  await setImmediate();
  await nextRead(t, () => fetch.mock.callCount(), 6000);
  await nextRead(t, () => fetch.mock.callCount(), 3000);
});

test("Check status shares a slow read and starts just one wait when it finishes", async t => {
  const pending = fakeTimers(t);
  const source = new FakeInvoiceSource("SEEN");
  const slow = Promise.withResolvers<Invoice | null>();
  const get = mock.fn(() => source.get(sampleNonce));
  const { view } = await mount("", { get });
  const calls = () => get.mock.callCount();
  t.mock.timers.tick(1000);
  view.clickButton("Check status");
  assert.equal(calls(), 2);
  await setImmediate();
  assert.equal(pending.size, 1);
  get.mock.mockImplementationOnce(() => slow.promise);
  await nextRead(t, calls, 3000);
  view.clickButton("Check status");
  assert.equal(pending.size, 1, "only the read timeout");
  t.mock.timers.tick(8500);
  assert.equal(calls(), 3);
  slow.resolve(await source.get(sampleNonce));
  await setImmediate();
  await nextRead(t, calls, 3000);
  await nextRead(t, calls, 3000);
});

test("a hidden page pauses reads and catches up the countdown before a stalled read on return", async t => {
  fakeTimers(t);
  setHidden(true);
  const source = new FakeInvoiceSource();
  source.expiresAt = Date.now() + 15_000;
  const get = t.mock.method(source, "get");
  const { view } = await mount("", source);
  const calls = () => get.mock.callCount();
  assert.equal(calls(), 0);
  setHidden(false);
  assert.equal(calls(), 1);
  await setImmediate();
  setHidden(true);
  t.mock.timers.tick(5000);
  assert.equal(calls(), 1);
  assert.equal(view.querySelector(".countdown").textContent, "00:10 left");
  setHidden(false);
  assert.equal(calls(), 2);
  await setImmediate();
  await nextRead(t, calls, 3000);
  setHidden(true);
  t.mock.timers.setTime(source.expiresAt); // Simulate suspended background timers.
  get.mock.mockImplementationOnce(() => new Promise(() => {}));
  setHidden(false);
  assert.equal(calls(), 4);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
  assert.equal(view.querySelector(".qr"), undefined);
  t.mock.timers.tick(9999);
  assert.equal(get.mock.calls[3].arguments[1].aborted, false);
  t.mock.timers.tick(1);
  await setImmediate();
  assert.equal(get.mock.calls[3].arguments[1].aborted, true);
  assert.equal(view.querySelector("h1").textContent, "Cannot check invoice status");
  await nextRead(t, calls, 6000);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("hiding during the last check cancels the read and cannot authorize the wallet", async t => {
  fakeTimers(t);
  const { view, options } = await mount();
  const connect = t.mock.method(options.browser, "connect");
  const get = t.mock.method(options.source, "get");
  const late = Promise.withResolvers<Invoice>();
  get.mock.mockImplementationOnce(() => late.promise);
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  setHidden(true);
  assert.equal(get.mock.calls[0].arguments[1].aborted, true);
  t.mock.timers.tick(20_000);
  assert.equal(get.mock.callCount(), 1);
  setHidden(false);
  assert.equal(get.mock.callCount(), 2);
  late.resolve((await new FakeInvoiceSource("SETTLED").get(sampleNonce))!);
  await setImmediate();
  assert.equal(connect.mock.callCount(), 0);
  assert.equal(view.querySelector("dialog"), undefined);
  assert.ok(view.querySelector(".qr"));
  await nextRead(t, () => get.mock.callCount(), 3000);
});

test("a queued poll cannot read after the checkout is removed", async () => {
  const get = mock.fn(async () => null);
  const { view } = await mount("", { get });
  const queued = poll;
  view.remove();
  (view as unknown as ZenvoyCheckout).disconnectedCallback();
  queued();
  await setImmediate();
  assert.equal(get.mock.callCount(), 1);
});

test("removing checkout aborts the read, stops the clock and removes the visibility listener", async t => {
  const pending = fakeTimers(t);
  const source = new FakeInvoiceSource();
  const get = t.mock.method(source, "get");
  const { view } = await mount("", source);
  get.mock.mockImplementationOnce(() => new Promise(() => {}));
  t.mock.timers.tick(3000);
  const time = view.querySelector(".countdown").textContent;
  view.remove();
  (view as unknown as ZenvoyCheckout).disconnectedCallback();
  assert.equal(get.mock.calls[1].arguments[1].aborted, true);
  assert.equal(visibility.size, 0);
  await setImmediate();
  assert.equal(pending.size, 0);
  setHidden(true);
  setHidden(false);
  t.mock.timers.tick(60_000);
  assert.equal(get.mock.callCount(), 2);
  assert.equal(view.querySelector(".countdown").textContent, time);
});

const recoveryScreens = ["CLOSED", "LOADING", "EMPTY", "INVALID", "INVALID_MEMO", "OFFLINE",
  "CHANGED", "REGRESSED", "DECLINED", "WRONG_NETWORK", "NO_HANDLER", "MISSING_WALLET", "UNKNOWN", "OPENED", "PENDING"];

test("no state, wallet help or recovery asks for or displays a Zcash transaction ID", async t => {
  fakeTimers(t);
  const txid = "cd".repeat(32);
  let state: State = "CREATED";
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json({ ...answer(state), txid }));
  function check(view: ElementStub) {
    assert.doesNotMatch(view.textContent, /transaction (?:id|hash)|txid/i);
    assert.ok(!view.textContent.includes(txid));
    assert.equal(view.querySelector("input"), undefined);
    assert.equal(view.querySelector("textarea"), undefined);
    for (const link of view.querySelectorAll("a")) assert.ok(!link.href.includes(txid));
  }
  for (state of states) {
    local.clear();
    const view = hosted();
    await setImmediate();
    if (view.querySelectorAll("button").some(b => b.textContent === "Wallet help")) view.clickButton("Wallet help");
    check(view);
  }
  const { startDemo } = await import("../hosted/demo.ts");
  for (const state of recoveryScreens) {
    const checkout = new ZenvoyCheckout();
    await startDemo(checkout, new URLSearchParams({ state }));
    await setImmediate();
    check(checkout as unknown as ElementStub);
  }
  state = "CREATED";
  const { view, options } = await mount("", new HttpInvoiceSource(shop));
  options.browser = noirWallet({ async request({ method }) {
    return method === "zcash_requestAccounts" ? { shielded: sampleAddress } : txid;
  } });
  view.clickButton("Pay with NoirWallet");
  check(view);
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
  check(view);
  state = "SETTLED";
  view.clickButton("Check status");
  await setImmediate();
  check(view);
  for (const { arguments: [, init] } of fetch.mock.calls) assert.deepEqual(JSON.parse(init.body), { nonce: sampleNonce });
});

test("even the largest received value cannot offer a zero or negative difference", async t => {
  fakeTimers(t);
  const invoice = answer("UNDERPAID");
  let received = invoice.challenge.amount;
  t.mock.method(globalThis, "fetch", async () => Response.json({ ...invoice, received }));
  const { view, encoded } = await mount("", new HttpInvoiceSource(shop));
  for (received of [invoice.challenge.amount, "100000001", "18446744073709551615"]) {
    view.clickButton("Check status");
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Checking your payment");
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.equal(view.querySelector(".qr"), undefined);
    assert.doesNotMatch(view.textContent, /zcash:|Pay only the difference|Copy amount/);
    assert.deepEqual(encoded, []);
  }
});

for (const state of ["SETTLED", "EXPIRED", "PAYOUT_MISMATCH"] as const) {
  test(state + " survives stale polls, outages and another terminal state", async () => {
    const initial = new FakeInvoiceSource();
    const { view, options, encoded } = await mount("", initial);
    initial.state = state;
    const stalePoll = poll;
    poll();
    await setImmediate();
    const title = { SETTLED: "Payment complete", EXPIRED: "Invoice expired",
      PAYOUT_MISMATCH: "Payment received, payout mismatch" }[state];
    assert.equal(view.querySelector("h1").textContent, title);
    if (state === "SETTLED") view.querySelector("details").open = true;
    for (const source of [
      new FakeInvoiceSource("CREATED"), new FakeInvoiceSource("UNDERPAID"),
      { async get() { throw new Error("offline"); } },
      new FakeInvoiceSource(state === "SETTLED" ? "EXPIRED" : "SETTLED"),
    ]) {
      options.source = source;
      stalePoll();
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, title);
      assert.equal(view.querySelector(".pay-control"), undefined);
      assert.equal(view.querySelector(".qr"), undefined);
      assert.equal(encoded.length, 1);
      if (state === "SETTLED") assert.equal(view.querySelector("details").open, true);
    }
  });
}

test("each state renders and announces its heading, including the receipt", async () => {
  const titles: Record<State, string> = {
    CREATED: "Pay with Zcash", UNDERPAID: "Amount still due", SEEN: "Payment found",
    CONFIRMED: "Confirmed on Zcash", UNDER_REVIEW: "Payment under review", SETTLING: "Paying the shop",
    FAILED_PAYOUT: "Payment received, shop payout failed", SETTLED: "Payment complete",
    PAYOUT_MISMATCH: "Payment received, payout mismatch", EXPIRED: "Invoice expired",
  };
  assert.deepEqual(Object.keys(titles).sort(), [...states].sort());
  for (const state of states) {
    local.clear();
    const source = new FakeInvoiceSource(state);
    const { view, encoded } = await mount("", source);
    assert.equal(view.querySelector("h1").textContent, titles[state]);
    const live = view.querySelector(".announcements");
    assert.equal(live.attributes.get("aria-live"), "polite");
    assert.equal(live.textContent, titles[state]);
    // Captions and badges are uppercased by the stylesheet.
    for (const selector of [".label", ".tag"]) {
      for (const node of view.querySelectorAll(selector)) {
        assert.ok(!states.some(code => code === node.textContent.toUpperCase()), node.textContent);
      }
    }
    assert.doesNotMatch(view.textContent, /CREATED|SEEN|CONFIRMED|SETTLING|SETTLED|EXPIRED|UNDERPAID|UNDER_REVIEW|FAILED_PAYOUT|PAYOUT_MISMATCH|Prepare payout|Check amount|Await .* event|sendTransaction|After cutoff/);
    if (state === "CREATED") {
      assert.equal(view.querySelector("a"), undefined);
      assert.match(encoded.at(-1)!, /^zcash:.*\?amount=0\.0412&memo=/);
    }
    if (state !== "CREATED" && state !== "UNDERPAID") {
      assert.equal(view.querySelector(".pay-control"), undefined);
    }
    if (state === "SETTLED") {
      const invoice = (await source.get(sampleNonce))!;
      assert.equal(invoice.state, "SETTLED");
      assert.equal(view.querySelector("a").href, "https://testnet.bscscan.com/tx/" + invoice.payoutTx);
      assert.match(view.textContent, /Shop received on BSC/);
      assert.equal(view.querySelector("a").referrerPolicy, "no-referrer");
      assert.ok(view.textContent.includes(invoice.invoiceKey));
      assert.ok(view.querySelector("a").textContent.includes(new URL("https://testnet.bscscan.com/tx/" + invoice.payoutTx).host));
      assert.match(view.textContent, /Return to the shop/);
      assert.equal(view.querySelector("dialog"), undefined);
      const technical = view.querySelector("details");
      assert.equal(technical.open, false);
      assert.equal(technical.querySelector("summary").textContent, "Technical details");
      assert.ok(technical.textContent.includes(invoice.invoiceKey));
      assert.ok(technical.textContent.includes(invoice.nonce));
      assert.doesNotMatch(view.textContent, /How to access the report|View receipt/);
    }
  }
});

test("the final status check keeps the review cancellable and explains a changed amount", async t => {
  const mark = t.mock.method(globals.window.localStorage, "setItem");
  for (const cancel of [true, false]) {
    const { view, options } = await mount();
    const invoice = (await options.source.get(sampleNonce))!;
    const read = Promise.withResolvers<Invoice>();
    options.source = { get: () => read.promise };
    const connect = mock.method(options.browser, "connect");
    view.clickButton("Pay with NoirWallet");
    const dialog = view.querySelector("dialog");
    view.clickButton("Continue to wallet");
    assert.equal(dialog.open, true);
    if (cancel) view.clickButton("Cancel");
    read.resolve(cancel ? invoice : { ...invoice, amountZatoshis: 1n });
    await setImmediate();
    assert.equal(mark.mock.calls.some(call => call.arguments[0] === marker()), false);
    assert.equal(connect.mock.callCount(), 0);
    assert.equal(view.querySelector("dialog"), undefined);
    if (cancel) {
      assert.match(view.querySelector(".announcements").textContent, /Cancelled/);
    } else {
      assert.match(view.querySelector(".announcements").textContent, /invoice changed/);
      assert.match(view.querySelector(".notice").textContent, /Contact the shop/);
      assert.equal(globals.document.activeElement, view.querySelector("h1"));
    }
  }
});

test("removal during the final status read stores no marker and contacts no wallet", async t => {
  const { view, options } = await mount();
  const invoice = (await options.source.get(sampleNonce))!;
  const read = Promise.withResolvers<Invoice>();
  options.source = { get: () => read.promise };
  const mark = t.mock.method(globals.window.localStorage, "setItem");
  const connect = t.mock.method(options.browser, "connect");
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  view.remove();
  (view as unknown as ZenvoyCheckout).disconnectedCallback();
  read.resolve(invoice);
  await setImmediate();
  assert.equal(mark.mock.callCount(), 0);
  assert.equal(connect.mock.callCount(), 0);
});

for (const polls of [1, 3]) {
  test(`UNDERPAID during the account request stops the send after ${polls} poll${polls > 1 ? "s" : ""}`, async () => {
    const source = new FakeInvoiceSource();
    const { view, options } = await mount("", source);
    const accounts = Promise.withResolvers<unknown>();
    const request = mock.fn(({ method }) =>
      method === "zcash_requestAccounts" ? accounts.promise : Promise.resolve("unexpected send"));
    options.browser = noirWallet({ request });
    view.clickButton("Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
    assertMarked();
    source.state = "UNDERPAID";
    for (let i = 0; i < polls; i++) {
      poll();
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
    }
    accounts.resolve({ shielded: sampleAddress });
    await setImmediate();
    assert.deepEqual(request.mock.calls.map(call => call.arguments), [[{ method: "zcash_requestAccounts" }]]);
    assert.equal(local.get(marker()), undefined);
    assert.equal(view.querySelector("h1").textContent, "Amount still due");
    assert.match(view.textContent, /The invoice changed or expired\. The wallet request stopped\./);
  });
}

test("a changed quote during wallet connection cancels the handoff before pay", async () => {
  const { view, options } = await mount();
  const original = (await options.source.get(sampleNonce))!;
  let invoice: Invoice = original;
  options.source = { async get() { return invoice; } };
  const pay = mock.fn(async () => ({ noTxid: true as const }));
  options.browser = {
    async connect() {
      invoice = { ...original, amountZatoshis: 1n };
      poll();
      await setImmediate();
    },
    async network() { return "testnet"; },
    pay,
  };
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  await setImmediate();
  assert.equal(pay.mock.callCount(), 0);
  assert.match(view.textContent, /invoice changed/);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("the checkout blocks mainnet, invalid memos and invalid nonces", async () => {
  const { view, options } = await mount("wallet=mainnet");
  const pay = mock.method(options.browser, "pay");
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Switch to testnet");
  assert.equal(pay.mock.callCount(), 0);
  const invoice = (await options.source.get(sampleNonce))!;
  for (const { view, encoded } of [
    await mount("", { async get() { return { ...invoice, nonce: "a\n" }; } }),
    await mount("state=INVALID_MEMO"),
  ]) {
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.deepEqual(encoded, []);
  }
});

test("an unknown outcome stays blocked through an outage and an unchanged invoice", async () => {
  const { view, options } = await mount("wallet=unknown");
  const source = options.source;
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  options.source = { async get() { throw new Error("Offline"); } };
  poll();
  await setImmediate();
  options.source = source;
  poll();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.equal(view.querySelector(".pay-control"), undefined);
  const seen = new FakeInvoiceSource("SEEN");
  seen.expiresAt = (await options.source.get(sampleNonce))!.expiresAt;
  options.source = seen;
  poll();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment found");
});

for (const state of ["offline", "UNDERPAID"] as const) {
  test(`a pending wallet request reaches Unknown outcome at the deadline after an ${state} poll`, async t => {
    fakeTimers(t);
    const source = new FakeInvoiceSource();
    source.expiresAt = Date.now() + 4000;
    const { view, options } = await mount("", source);
    const pay = t.mock.method(options.browser, "pay", () => new Promise(() => {}));
    startWallet(view);
    await setImmediate();
    assert.equal(pay.mock.callCount(), 1);

    if (state === "offline") t.mock.method(source, "get", async () => { throw Error(); });
    else source.state = state;
    t.mock.timers.tick(3000);
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
    t.mock.timers.tick(1000);
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    noRequest(view);
  });
}

for (const when of ["before", "after"]) {
  test(`a polled EXPIRED preserves wallet uncertainty ${when} the local deadline`, async t => {
    fakeTimers(t);
    for (const [route, heading] of [
      ["open send", "Waiting for payment"], ["missing txid", "Unknown outcome"], ["protocol handler", "Check your wallet"],
    ]) {
      local.clear();
      const source = new FakeInvoiceSource();
      const { view, options } = await mount("", source);
      const request = mock.fn(async ({ method }) => {
        if (method === "zcash_requestAccounts") return { shielded: sampleAddress };
        if (route === "open send") return new Promise(() => {});
      });
      const open = mock.fn();
      options.browser = noirWallet({ request });
      options.mobile = zip321Wallet(open, async () => "testnet");
      view.clickButton(route === "protocol handler" ? "Open in a wallet app" : "Pay with NoirWallet");
      view.clickButton("Continue to wallet");
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, heading, route);
      setHidden(true);
      if (when === "after") t.mock.timers.tick(source.expiresAt - Date.now() + 1);
      source.state = "EXPIRED";
      setHidden(false);
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, "Unknown outcome", route);
      assert.match(view.querySelector(".recovery").textContent, /ask the shop for a new invoice.*Contact the shop/);
      assert.match(view.textContent, /Do not send again/);
      assert.doesNotMatch(view.textContent, /Back to invoice|No payment was sent/i);
      assert.equal(view.querySelector(".qr"), undefined);
      assert.equal(view.querySelector(".pay-control"), undefined);
      assertMarked();
      assert.equal(request.mock.callCount(), route === "protocol handler" ? 0 : 2);
      assert.equal(open.mock.callCount(), route === "protocol handler" ? 1 : 0);
    }
  });
}

test("only the demo wiring supplies preview notices, including in dialogs and receipts", async () => {
  const preview = /Fictional|Sample|No funds move|mock payout|No transaction was broadcast|this preview/i;
  const demo = await mount();
  assert.match(demo.view.textContent, /Sample invoice/);
  assert.match(globals.document.title, /^Demo · /);
  demo.view.clickButton("Pay with NoirWallet");
  assert.match(demo.view.querySelector("dialog").textContent, /Fictional address/);
  assert.match((await mount("state=SETTLED")).view.textContent, /No transaction was broadcast/);

  const checkout = new ZenvoyCheckout();
  const view = checkout as unknown as ElementStub;
  const request = mock.fn(async () => ({ shielded: sampleAddress }));
  const open = mock.fn();
  for (const state of states) {
    local.clear();
    checkout.start({
      nonce: sampleNonce, merchant: shop, source: new FakeInvoiceSource(state), walletName: "NoirWallet", detected: true,
      browser: noirWallet({ request }),
      mobile: zip321Wallet(open, async () => "testnet"),
      uri: paymentUri, encoder: demo.options.encoder,
    });
    await setImmediate();
    assert.doesNotMatch(view.textContent, preview);
    if (state === "CREATED") view.clickButton("Pay with NoirWallet");
    if (state === "UNDERPAID") view.clickButton("Open in a wallet app");
    if (state === "SETTLED") view.querySelector("details").open = true;
    await setImmediate();
    assert.equal(request.mock.callCount(), 0, "review must not contact NoirWallet");
    assert.equal(open.mock.callCount(), 0, "review must not open a wallet");
    assert.doesNotMatch(view.textContent, preview);
  }
});

function assertTestnetButton(root: ElementStub, label: string) {
  const group = root.querySelectorAll(".pay-control")
    .find(control => control.querySelector("button")?.textContent === label);
  assert.equal(group?.querySelector(".tag")?.textContent, "Testnet", label);
}

function assertTestnetReview(review: ElementStub) {
  assert.equal(review.querySelectorAll(".tag").length, 1);
  assert.match(review.textContent, /Shielded Zcash/);
  assert.match(review.textContent, /Pay only if you started this order\.Cancel/);
  assert.equal(review.textContent.match(/testnet/gi)?.length, 1);
  const details = review.querySelector("details");
  assert.equal(details.open, false);
  assert.deepEqual(review.querySelectorAll("button").filter(b => !details.contains(b)).map(b => b.textContent),
    ["Cancel", "Continue to wallet"]);
  assertTestnetButton(review, "Continue to wallet");
}

for (const state of ["CREATED", "UNDERPAID"]) {
  test(`${state} lets the wallet confirm and rechecks before returning after cancellation`, async () => {
    const { view, options, encoded } = await mount("state=" + state);
    const opened: string[] = [];
    options.mobile = zip321Wallet(uri => { opened.push(uri); }, async () => "testnet");
    assert.match(view.textContent, /Switch your wallet to testnet\./);
    assert.equal(view.textContent.match(/Switch your wallet to testnet/g)?.length, 1);
    assert.equal(view.textContent.match(/testnet/gi)?.length, view.querySelectorAll(".pay-control").length + 1);
    assertTestnetButton(view, "Open in a wallet app");
    assertTestnetButton(view, "Pay with NoirWallet");
    view.clickButton("Open in a wallet app");
    const review = view.querySelector("dialog");
    assertTestnetReview(review);
    assert.match(review.textContent, /Nothing is sent until you confirm in your wallet/);
    assert.doesNotMatch(view.textContent, /confirm send|confirm payment|this sends/i);
    assert.deepEqual(opened, []);
    view.clickButton("Continue to wallet");
    await setImmediate();
    assert.equal(opened.length, 1);
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.doesNotMatch(view.textContent, /ask the shop for a new invoice/i);
    const source = options.source;
    options.source = { async get() { throw new Error("offline"); } };
    view.clickButton("I did not send. Back to invoice");
    await setImmediate();
    assert.equal(view.querySelector(".pay-control"), undefined);
    options.source = source;
    view.clickButton("I did not send. Back to invoice");
    await setImmediate();
    assert.ok(view.querySelector(".pay-control"));
    assert.equal(opened[0], encoded[0]);
  });
}

test("returning after a protocol handoff cannot reopen a paid invoice", async () => {
  const { view, options } = await mount();
  options.mobile = zip321Wallet(() => {}, async () => "testnet");
  view.clickButton("Open in a wallet app");
  view.clickButton("Continue to wallet");
  await setImmediate();
  const seen = new FakeInvoiceSource("SEEN");
  seen.expiresAt = (await options.source.get(sampleNonce))!.expiresAt;
  options.source = seen;
  view.clickButton("I did not send. Back to invoice");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment found");
  assert.equal(view.querySelector(".pay-control"), undefined);
});

test("a missing protocol handler or declined wallet returns directly to available options", async () => {
  for (const scenario of ["no-handler", "declined"]) {
    const { view } = await mount("wallet=" + scenario);
    view.clickButton(scenario === "declined" ? "Pay with NoirWallet" : "Open in a wallet app");
    view.clickButton("Continue to wallet");
    await setImmediate();
    view.clickButton("Back to invoice");
    await setImmediate();
    assert.ok(view.querySelector(".pay-control"));
    assert.ok(view.querySelector(".qr"));
  }
});

test("deadlines show both calendar dates and support comes from the shop", async () => {
  const { view, options } = await mount();
  const { expiresAt } = (await options.source.get(sampleNonce))!;
  const date = new Date(expiresAt);
  const local = date.toLocaleString("en", { dateStyle: "medium", timeStyle: "medium" });
  const expiry = `${local} local [${date.toISOString().slice(0, 19).replace("T", " ")} UTC]`;
  assert.ok(view.textContent.includes(expiry));
  view.clickButton("Pay with NoirWallet");
  assert.ok(view.querySelector("dialog").textContent.includes(expiry));
  for (const state of ["EXPIRED", "FAILED_PAYOUT", "UNDER_REVIEW", "PAYOUT_MISMATCH"]) {
    const { view, options } = await mount("state=" + state);
    assert.match(view.textContent, /support@example.com/);
    options.merchant = { name: "Test" };
    (view as unknown as ZenvoyCheckout).start(options);
    await setImmediate();
    assert.match(view.textContent, /Contact the shop for help\./);
  }
});

function recordCopies(t: TestContext, result?: Promise<void>) {
  const copied: string[] = [];
  Object.defineProperty(navigator, "clipboard", { configurable: true,
    value: { async writeText(text: string) { copied.push(text); return result; } } });
  t.after(() => { Reflect.deleteProperty(navigator, "clipboard"); });
  return copied;
}

test("each QR, keyboard copy action and wallet receives the same complete request", async t => {
  const copied = recordCopies(t);
  for (const state of ["CREATED", "UNDERPAID"]) {
    local.clear();
    const { view, encoded, options } = await mount("state=" + state);
    const invoice = (await options.source.get(sampleNonce))!;
    const amount = state === "CREATED" ? "0.0412" : "0.0012";
    const uri = `zcash:${invoice.address}?amount=${amount}&memo=${Buffer.from(invoiceMemo(invoice.nonce)).toString("base64url")}`;
    const fields = view.querySelectorAll(".copy-value");
    const short = (value: string) => value.slice(0, 12) + "…" + value.slice(-8);
    assert.deepEqual(fields.map(el => el.textContent), [amount, short(invoice.address), invoiceMemo(invoice.nonce), short(uri)]);
    assert.ok(fields.every(el => el.dir === "ltr"));
    for (const kind of ["amount", "address", "memo", "payment link"]) view.clickButton("Copy " + kind);
    await setImmediate();
    assert.deepEqual(copied.splice(0), [amount, invoice.address, invoiceMemo(invoice.nonce), uri]);
    view.clickButton("Show all");
    view.clickButton("Show all");
    assert.deepEqual(fields.map(el => el.textContent), [amount, invoice.address, invoiceMemo(invoice.nonce), uri]);
    view.clickButton("Show less");
    assert.equal(fields[1].textContent, short(invoice.address));
    assert.deepEqual(encoded, [uri]);
    for (const result of view.querySelectorAll(".copy-result")) {
      assert.equal(result.attributes.get("role"), "status");
      assert.match(result.textContent, /copied/);
    }
    const open = mock.fn();
    options.mobile = zip321Wallet(open, async () => "testnet");
    view.clickButton("Open in a wallet app");
    view.clickButton("Continue to wallet");
    await setImmediate();
    assert.deepEqual(open.mock.calls[0].arguments, [uri]);
  }
});

for (const state of ["CREATED", "UNDERPAID"]) {
  for (const [kind, review] of [
    ["payment link", ""], ["address", ""], ["address", "Open in a wallet app"], ["address", "Pay with NoirWallet"],
  ]) {
    async function setup(t: TestContext) {
      fakeTimers(t);
      const { view, options, encoded } = await mount("state=" + state);
      const invoice = (await options.source.get(sampleNonce))!;
      if (review) view.clickButton(review);
      const target = review ? view.querySelector("dialog") : view;
      if (review) target.querySelector("details").open = true;
      const field = target.querySelectorAll(".copy-field")
        .find(f => f.querySelector("dt").textContent.toLowerCase().startsWith(kind))!;
      const value = kind === "address" ? invoice.address : encoded[0];
      const selected: string[] = [];
      Object.assign(document, { createRange: () => ({
        selectNodeContents(node: ElementStub) { selected.push(node.textContent); },
      }) });
      Object.assign(window, { getSelection: () => ({ removeAllRanges() {}, addRange() {} }) });
      t.after(() => {
        Reflect.deleteProperty(document, "createRange");
        Reflect.deleteProperty(window, "getSelection");
      });
      return { view, target, field, invoice, value, selected };
    }

    const where = review || "the pay screen";
    test(`${state} stops copying the ${kind} at the cutoff on ${where}`, async t => {
      const { view, target, field, invoice, value, selected } = await setup(t);
      const button = target.querySelectorAll("button").find(b => b.textContent === "Copy " + kind)!;
      const click = () => button.dispatchEvent(new Event("click"));
      let now = invoice.expiresAt - 1;
      t.mock.method(Date, "now", () => now);

      // With no clipboard, the same click selects the exact text for manual copy.
      click();
      assert.deepEqual(selected.splice(0), [value]);
      const copied = recordCopies(t);
      click();
      await setImmediate();
      assert.deepEqual(copied.splice(0), [value]);
      if (review) {
        assert.equal(target.open, true);
        assert.equal(view.querySelector("dialog"), target);
      }

      now = invoice.expiresAt;
      target.clickButton("Copy memo");
      click();
      assert.deepEqual(copied.splice(0), [invoiceMemo(invoice.nonce)]);
      assert.deepEqual(selected, []);
      assert.equal(view.querySelector("h1").textContent, "Payment window closed");
      if (review) assert.equal(target.open, false);
      assert.equal(view.querySelector("dialog"), undefined);
      assert.equal(view.querySelector(".qr"), undefined);
      view.clickButton("Copy memo");
      await setImmediate();
      assert.deepEqual(copied.splice(0), [invoiceMemo(invoice.nonce)]);

      // Even a retained button must stay blocked after the clock moves back.
      now--;
      click();
      await setImmediate();
      assert.deepEqual(copied, []);
      Reflect.deleteProperty(navigator, "clipboard");
      click();
      await setImmediate();
      assert.deepEqual(selected, []);
      assert.equal(view.querySelector("h1").textContent, "Payment window closed");
      view.clickButton("Copy memo");
      assert.deepEqual(selected, [invoiceMemo(invoice.nonce)]);
    });

    for (const when of ["before", "at"]) {
      test(`${state} clipboard refusal ${when} the cutoff for the ${kind} on ${where}`, async t => {
        const { view, target, field, invoice, value, selected } = await setup(t);
        const focus = t.mock.method(field.querySelector(".copy-value"), "focus");
        const feedback = field.querySelector(".copy-result");
        const write = Promise.withResolvers<void>();
        const attempted = recordCopies(t, write.promise);
        let now = invoice.expiresAt - 2;
        t.mock.method(Date, "now", () => now);
        target.clickButton("Copy " + kind);
        assert.deepEqual(attempted, [value]);
        now = when === "before" ? invoice.expiresAt - 1 : invoice.expiresAt;
        write.reject(new Error("Clipboard denied"));
        await setImmediate();
        if (when === "before") {
          assert.deepEqual(selected, [value]);
          assert.match(feedback.textContent, /Press Ctrl\+C/);
        } else {
          assert.deepEqual(selected, []);
          assert.equal(focus.mock.callCount(), 0);
          assert.equal(feedback.textContent, "");
          assert.equal(view.querySelector("h1").textContent, "Payment window closed");
        }
      });
    }

    for (const clipboard of [true, false]) {
      test(`${state} first late ${kind} click on ${where} ${clipboard ? "with" : "without"} a clipboard`, async t => {
        const { view, target, invoice, selected } = await setup(t);
        const copied = recordCopies(t);
        if (!clipboard) Reflect.deleteProperty(navigator, "clipboard");
        t.mock.method(Date, "now", () => invoice.expiresAt + 1);
        target.clickButton("Copy " + kind);
        assert.deepEqual(copied, []);
        assert.deepEqual(selected, []);
        assert.equal(view.querySelector("h1").textContent, "Payment window closed");
      });
    }
  }
}

test("reloading the demo after a sample payment resets only the sample invoice", async () => {
  const { startDemo } = await import("../hosted/demo.ts");
  const load = async () => {
    const checkout = new ZenvoyCheckout();
    await startDemo(checkout, new URLSearchParams());
    await setImmediate();
    return checkout as unknown as ElementStub;
  };
  const view = await load();
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment found");
  assertMarked();
  const other = String(Date.now());
  local.set(marker("other"), other);

  const reload = await load();
  assert.equal(reload.querySelector("h1").textContent, "Pay with Zcash");
  assert.ok(reload.querySelector(".pay-control"));
  assert.equal(local.has(marker()), false);
  assert.equal(local.get(marker("other")), other);
});

test("hosted checkout keeps ZIP-321 available, contacts Noir only after review and blocks a second payment on reload", async t => {
  const source = new FakeInvoiceSource();
  const invoice = (await source.get(sampleNonce))!;
  t.mock.method(HttpInvoiceSource.prototype, "get", source.get.bind(source));
  t.after(() => { Reflect.deleteProperty(window, "noirwallet"); });
  const fallback = hosted();
  await setImmediate();
  assert.match(fallback.textContent, /Scan with your Zcash wallet/);
  assert.doesNotMatch(fallback.textContent, /Pay with NoirWallet/);
  assert.ok(fallback.querySelector(".qr"));
  fallback.clickButton("Show all");
  fallback.clickButton("Show all");
  assert.ok(fallback.textContent.includes("zcash:" + invoice.address));

  const assign = mock.fn();
  Object.assign(window, { location: { assign } });
  t.after(() => { Reflect.deleteProperty(window, "location"); });
  const link = fallback.querySelectorAll(".copy-value").find(el => el.textContent.startsWith("zcash:"))!;
  fallback.clickButton("Open in a wallet app");
  fallback.clickButton("Continue to wallet");
  await setImmediate();
  assert.deepEqual(assign.mock.calls.map(call => call.arguments), [[link.textContent]]);
  fallback.clickButton("I did not send. Back to invoice");
  await setImmediate();

  const request = mock.fn(async ({ method }) =>
    method === "zcash_requestAccounts" ? { shielded: invoice.address } : "txid");
  Object.assign(window, { noirwallet: { isNoirWallet: true, zcash: { request } } });
  const view = hosted();
  await setImmediate();
  view.clickButton("Pay with NoirWallet");
  assert.equal(request.mock.callCount(), 0);
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.deepEqual(request.mock.calls.map(call => call.arguments[0].method),
    ["zcash_requestAccounts", "zcash_sendTransaction"]);

  const reload = hosted();
  await setImmediate();
  assert.equal(reload.querySelector("h1").textContent, "Unknown outcome");
  assert.deepEqual(reload.querySelectorAll("button").map(button => button.textContent), ["Check status"]);
  assert.equal(reload.querySelector(".qr"), undefined);
  assertMarked("shop");
});

test("an unavailable browser wallet leaves the QR and protocol routes enabled", async () => {
  const { view } = await mount("wallet=missing");
  assert.match(view.textContent, /Scan with your Zcash wallet/);
  assert.match(view.textContent, /Switch your wallet to testnet\./);
  assert.doesNotMatch(view.textContent, /Pay with NoirWallet/);
  assert.ok(view.querySelector(".qr"));
  view.clickButton("Open in a wallet app");
  assert.ok(view.querySelector("dialog"));
});

test("status exists before the first message and check status preserves a new heading", async () => {
  const checkout = new ZenvoyCheckout();
  const view = checkout as unknown as ElementStub;
  const options = demoOptions(new URLSearchParams("state=LOADING"));
  checkout.start(options);
  const live = view.querySelector(".announcements");
  assert.equal(live.attributes.get("role"), "status");
  assert.equal(live.textContent, "");
  await setImmediate();
  assert.equal(live.textContent, "Retrieving your invoice");

  const source = new FakeInvoiceSource("SEEN");
  const mounted = await mount("", source);
  const region = mounted.view.querySelector(".announcements");
  mounted.view.clickButton("Check status");
  await setImmediate();
  assert.match(region.textContent, /Checked at .* UTC\. No change\./);
  source.state = "CONFIRMED";
  mounted.view.clickButton("Check status");
  await setImmediate();
  assert.equal(region, mounted.view.querySelector(".announcements"));
  assert.equal(region.textContent, "Confirmed on Zcash");

  mounted.view.querySelector("button").focus();
  source.state = "SETTLING";
  mounted.view.clickButton("Check status");
  await setImmediate();
  assert.equal(globals.document.activeElement, mounted.view.querySelector("h1"));
  assert.equal(region.textContent, "");
});

test("a changed invoice closes review and help dialogs with a reason and focus", async () => {
  for (const [state, trigger] of [
    ["CREATED", "Pay with NoirWallet"], ["UNDERPAID", "Open in a wallet app"],
    ["SEEN", "Wallet help"],
  ]) {
    const { view, options } = await mount("state=" + state);
    view.clickButton(trigger);
    const dialog = view.querySelector("dialog");
    assert.equal(dialog.attributes.get("aria-labelledby"), dialog.querySelector("h2").id);
    poll();
    await setImmediate();
    assert.equal(dialog.open, true);
    const original = (await options.source.get(sampleNonce))!;
    options.source = { async get() { return { ...original, payoutAmount: 1n }; } };
    poll();
    await setImmediate();
    assert.equal(dialog.returnValue, "changed");
    assert.equal(view.querySelector("dialog"), undefined);
    assert.equal(globals.document.activeElement, view.querySelector("h1"));
    assert.match(view.querySelector(".notice").textContent, /invoice changed/);
    assert.match(view.querySelector(".announcements").textContent, /invoice changed/);
  }
});

test("a changed quote stays blocked even after an outage or a later matching read", async () => {
  const original = (await new FakeInvoiceSource().get(sampleNonce))!;
  for (const change of [
    { amountZatoshis: 1n }, { nonce: "different" }, { network: "mainnet" },
    { invoiceKey: "0x" + "2".repeat(64) }, { payoutAmount: 1n }, { payoutDecimals: 3 },
    { address: "utest1dfkshvmgz9pnclw7u5dqlqlxuucfzdjyemql97h52cn34t4phtxv7ne658hnen39wjzdg7erpnxl2dvamvxe0p9ddacq57ffjwnvtq73c2h78x354szr9spy9tn7qn9f7dqgs79c84x" },
  ]) {
    const shared = structuredClone(original);
    const { view, encoded, options } = await mount("", { async get() { return shared; } });
    const source = options.source;
    options.source = { async get() { throw new Error("offline"); } };
    poll();
    await setImmediate();
    options.source = source;
    for (const next of [change, original]) {
      Object.assign(shared, next);
      poll();
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, "This invoice changed");
      assert.doesNotMatch(view.textContent, /reload/i);
      assert.equal(view.querySelector(".qr"), undefined);
      assert.equal(view.querySelector(".pay-control"), undefined);
      assert.equal(encoded.length, 1);
    }
  }
});

test("a stalled poll clears the old QR, allows retry and ignores a late answer", async t => {
  const { view, options, encoded } = await mount();
  const source = options.source;
  const stalled = Promise.withResolvers<Invoice>();
  options.source = { get: () => stalled.promise };
  t.mock.timers.enable({ apis: ["setTimeout"] });
  t.mock.method(globals.window, "setTimeout", setTimeout);
  t.mock.method(globals.window, "clearTimeout", clearTimeout);
  poll();
  t.mock.timers.tick(10_000);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Cannot check invoice status");
  assert.equal(view.querySelector(".qr"), undefined);
  assert.equal(view.querySelector(".pay-control"), undefined);
  options.source = source;
  view.clickButton("Check status");
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
  assert.equal(encoded.length, 2);
  stalled.resolve((await new FakeInvoiceSource("EXPIRED").get(sampleNonce))!);
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
});

test("only the BSC testnet explorer can link out of settlement", async () => {
  const invoice = (await new FakeInvoiceSource("SETTLED").get(sampleNonce))!;
  const { payoutTx, ...withoutTx } = invoice;
  const { view } = await mount("", { async get() { return withoutTx; } });
  assert.equal(view.querySelector("h1").textContent, "Payment complete");
  assert.ok(view.textContent.includes(invoice.invoiceKey));
  assert.equal(view.querySelector("a"), undefined);
  for (const payoutTx of ["0x123", "https://other.example", "javascript:alert(1)", "0x" + "B".repeat(64)]) {
    const invalid = await mount("", { async get() { return { ...invoice, payoutTx }; } });
    assert.equal(invalid.view.querySelector("a"), undefined);
    assert.equal(invalid.view.querySelector("h1").textContent, "Invalid invoice");
  }
});

test("the demo entry alone previews wallet issues", async () => {
  const options = demoOptions(new URLSearchParams("state=DECLINED"));
  assert.ok(!("initialIssue" in options));
  const checkout = new ZenvoyCheckout();
  const view = checkout as unknown as ElementStub;
  checkout.start({ ...options, initialIssue: "DECLINED", source: new FakeInvoiceSource() });
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
  const { startDemo } = await import("../hosted/demo.ts");
  const preview = new ZenvoyCheckout();
  const card = preview as unknown as ElementStub;
  await startDemo(preview, new URLSearchParams("state=DECLINED"));
  assert.equal(card.querySelector("h1").textContent, "Wallet connection failed");
  card.clickButton("Back to invoice");
  await setImmediate();
  assert.ok(card.querySelector(".qr"));
});

for (const state of ["CREATED", "UNDERPAID"] as const) {
  test(state + " closes the review and QR at local expiry without a poll", async t => {
    const now = Date.UTC(2026, 11, 31, 23, 55);
    fakeTimers(t, now);
    const { view } = await mount("state=" + state);
    const local = new Date(now + 600_000).toLocaleString("en", { dateStyle: "medium", timeStyle: "medium" });
    const deadline = local + " local [2027-01-01 00:05:00 UTC]";
    const prefix = "Expires ";
    assert.ok(view.textContent.includes(prefix + deadline));
    view.clickButton("Open in a wallet app");
    const dialog = view.querySelector("dialog");
    assert.equal(dialog.querySelector(".value").textContent, state === "CREATED" ? "0.0412 ZEC" : "0.0012 ZEC");
    assert.ok(dialog.textContent.includes("Invoice expires at " + deadline));
    setHidden(true);
    t.mock.timers.tick(599_999);
    assert.equal(dialog.open, true);
    t.mock.timers.tick(1);
    assert.equal(dialog.open, false);
    assert.match(view.querySelector(".notice").textContent, /payment window ended/i);
    assert.doesNotMatch(view.textContent, /invoice changed/);
    assert.equal(view.querySelector("h1").textContent, "Payment window closed");
    assert.ok(view.textContent.includes("Payment deadline " + deadline));
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector(".pay-control"), undefined);
  });
}

test("changed terms preserve the highest credit and carry progress through reload", async () => {
  const source = new FakeInvoiceSource("UNDERPAID");
  const { view } = await mount("", source);
  assert.match(local.get(progressKey())!, /:UNDERPAID:4000000$/);
  source.expiresAt++;
  source.state = "SEEN";
  view.clickButton("Check status");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "This invoice changed");
  noRequest(view);
  assert.match(local.get(progressKey())!, /:SEEN:4000000$/);
  const reload = await mount("state=UNDERPAID");
  assert.equal(reload.view.querySelector("h1").textContent, "Payment status moved backwards");
  noRequest(reload.view);
});

test("the original terms stay pinned across progress, repeated reads and a missing invoice", async () => {
  const source = new FakeInvoiceSource();
  const { view, options } = await mount("", source);
  source.state = "UNDERPAID";
  for (const next of [source, source, { async get() { return null; } }]) {
    options.source = next;
    poll();
    await setImmediate();
  }
  const partial = (await source.get(sampleNonce))!;
  options.source = { async get() { return { ...partial, payoutDecimals: 3 }; } };
  poll();
  await setImmediate();
  assert.match(view.textContent, /invoice changed/);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("a changed invoice cannot replace wallet uncertainty or invite a retry", async () => {
  for (const wallet of ["unknown", "opened", "pending"]) {
    local.clear();
    const { view, options } = await mount("wallet=unknown");
    const invoice = (await options.source.get(sampleNonce))!;
    if (wallet === "opened") options.mobile = zip321Wallet(() => {}, async () => "testnet");
    if (wallet === "pending") options.browser = noirWallet({
      async request({ method }) {
        return method === "zcash_requestAccounts" ? { shielded: invoice.address } : "sent";
      },
    });
    view.clickButton(wallet === "opened" ? "Open in a wallet app" : "Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    options.source = { async get() { return { ...invoice, invoiceKey: "0x" + "1".repeat(64) }; } };
    poll();
    await setImmediate();
    assert.match(view.textContent, /invoice changed/i);
    assert.match(view.textContent, /wallet history/i);
    assert.match(view.textContent, /Do not send again/);
    assert.doesNotMatch(view.textContent, /reload|back to invoice/i);
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector(".pay-control"), undefined);
  }
});

test("a partial payment cannot silently re-enable a wallet with an uncertain result", async () => {
  const { view, options } = await mount("wallet=unknown");
  const invoice = (await options.source.get(sampleNonce))!;
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  options.source = { async get() { return { ...invoice, state: "UNDERPAID", receivedZatoshis: 1n }; } };
  poll();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.equal(view.querySelector(".qr"), undefined);
});

test("backward invoice transitions stop payment even across unavailable reads", async () => {
  const earlierStates: [State, State[]][] = [
    ["UNDERPAID", ["CREATED"]],
    ["SEEN", ["CREATED", "UNDERPAID"]],
    ["CONFIRMED", ["CREATED", "UNDERPAID"]],
    ["UNDER_REVIEW", ["CREATED", "UNDERPAID", "EXPIRED"]],
    ["SETTLING", ["CREATED", "UNDERPAID", "SEEN", "CONFIRMED", "UNDER_REVIEW"]],
    ["FAILED_PAYOUT", ["CREATED", "UNDERPAID", "SEEN", "CONFIRMED", "UNDER_REVIEW"]],
  ];
  for (const [state, refused] of earlierStates) {
    for (const earlier of refused) {
      local.clear();
      const source = new FakeInvoiceSource(state);
      const { view, options, encoded } = await mount("", source);
      for (const gap of [{ async get() { throw Error(); } }, { async get() { return null; } }]) {
        options.source = gap;
        poll();
        await setImmediate();
      }
      options.source = source;
      const before = encoded.length;
      for (const next of [earlier, "CREATED"] as const) {
        source.state = next;
        poll();
        await setImmediate();
        assert.match(view.textContent, /status moved backwards/i, state + " to " + earlier);
        assert.match(view.textContent, /Do not send again/);
        assert.equal(view.querySelector(".pay-control"), undefined);
        assert.equal(view.querySelector(".qr"), undefined);
        assert.equal(encoded.length, before);
      }
    }
  }
});

test("reloading a nonce during or after a wallet request never presents another QR", async () => {
  for (const result of ["unknown", "opened", "pending"]) {
    local.clear();
    const { view, options } = await mount("wallet=unknown");
    if (result === "opened") options.mobile = zip321Wallet(() => {}, async () => "testnet");
    if (result === "pending") options.browser = noirWallet({
      async request({ method }) {
        return method === "zcash_requestAccounts" ? { shielded: sampleAddress } : new Promise(() => {});
      },
    });
    view.clickButton(result === "opened" ? "Open in a wallet app" : "Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    const reload = await mount("state=UNDERPAID");
    assert.match(reload.view.textContent, /Do not send again/);
    assert.deepEqual(reload.encoded, []);
    assert.equal(reload.view.querySelector(".pay-control"), undefined);
    assert.match((await mount("state=SEEN")).view.textContent, /Payment found/);
  }
});

test("a failed local storage write blocks wallet dispatch and a decline releases the nonce", async t => {
  const { view, options } = await mount("wallet=declined");
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.ok((await mount()).view.querySelector(".qr"));
  view.clickButton("Back to invoice");
  await setImmediate();
  const pay = t.mock.method(options.browser, "pay");
  t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(pay.mock.callCount(), 0);
  assert.match(view.textContent, /Do not send again/);
});

test("stale review and handoff controls cannot submit a superseded balance", async t => {
  const source = new FakeInvoiceSource();
  const { view, options } = await mount("", source);
  const connect = t.mock.method(options.browser, "connect");
  const oldButton = view.querySelectorAll("button").find(b => b.textContent === "Open in a wallet app")!;
  view.clickButton("Pay with NoirWallet");
  const dialog = view.querySelector("dialog");
  source.state = "UNDERPAID";
  poll();
  await setImmediate();
  oldButton.dispatchEvent(new Event("click"));
  assert.equal(view.querySelector("dialog"), undefined);
  const balanceQr = view.querySelector(".qr");
  assert.ok(balanceQr);
  dialog.showModal();
  dialog.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(connect.mock.callCount(), 0);
  assert.equal(view.querySelector(".qr"), balanceQr);
});

test("an old return action cannot clear a newer unknown result", async () => {
  const { view, options } = await mount("wallet=declined");
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  const back = view.querySelector("button");
  view.clickButton("Back to invoice");
  await setImmediate();
  options.browser = demoOptions(new URLSearchParams("wallet=unknown")).browser;
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  back.dispatchEvent(new Event("click"));
  await setImmediate();
  assert.match(view.textContent, /Unknown outcome/);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("the balance follows each read even after an outage, a fall or full credit", async () => {
  const sample = (await new FakeInvoiceSource("UNDERPAID").get(sampleNonce))!;
  let receivedZatoshis = 2_000_000n;
  const source = { async get() { return { ...sample, state: "UNDERPAID" as const, receivedZatoshis }; } };
  const { view, options, encoded } = await mount("", source);
  assert.match(encoded.at(-1)!, /amount=0\.0212&/);
  options.source = { async get() { return null; } };
  poll();
  await setImmediate();
  options.source = source;
  for (const [received, amount] of [
    [1_000_000n, ""], [0n, ""], [2_000_000n, "0.0212"], [4_119_999n, "0.00000001"],
    [4_120_000n, ""], [4_120_001n, ""], [4_119_999n, ""],
  ] as const) {
    receivedZatoshis = received;
    poll();
    await setImmediate();
    assert.equal(!!view.querySelector(".qr"), !!amount);
    assert.equal(!!view.querySelector(".pay-control"), !!amount);
    if (amount) assert.ok(encoded.at(-1)!.includes("amount=" + amount + "&"));
    else {
      assert.match(view.textContent, /Checking your payment/);
      assert.doesNotMatch(view.textContent, /zcash:|Pay only the difference/);
    }
  }
});

test("a changed deadline stops payment before and after the cutoff", async t => {
  fakeTimers(t);
  for (const expired of [false, true]) {
    const source = new FakeInvoiceSource();
    const { view } = await mount("", source);
    setHidden(true);
    if (expired) t.mock.timers.tick(600_000);
    source.expiresAt += 600_000;
    setHidden(false);
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "This invoice changed");
    assert.equal(view.querySelector(".qr"), undefined);
  }
});

test("every pair of invoice states follows the shared table", async () => {
  const graph: Record<string, { payable: boolean; next: string[] }> = sharedStates.states;
  // Polls can skip states, so a state is accepted when any path leads to it.
  function reachable(from: string, to: string, visited: string[] = []): boolean {
    return from === to || graph[from].next.some(next =>
      !visited.includes(next) && reachable(next, to, [...visited, from]));
  }
  assert.deepEqual([...states].sort(), Object.keys(graph).sort());
  for (const state of states) {
    for (const next of states) {
      local.clear();
      const source = new FakeInvoiceSource(state);
      const { view } = await mount("", source);
      const initial = view.querySelector("h1").textContent;
      source.state = next;
      poll();
      await setImmediate();
      const pair = state + " → " + next;
      const allowed = reachable(state, next);
      if (!graph[state].next.length) {
        assert.equal(view.querySelector("h1").textContent, initial, pair);
      } else if (allowed) {
        const expected = await mount("state=" + next);
        assert.equal(view.querySelector("h1").textContent, expected.view.querySelector("h1").textContent, pair);
      } else {
        assert.match(view.textContent, /status moved backwards/i, pair);
      }
      const payable = allowed && graph[next].payable;
      assert.equal(!!view.querySelector(".qr"), payable, pair);
      assert.equal(!!view.querySelector(".pay-control"), payable, pair);
    }
  }
});

test("failed and unacknowledged Noir sends keep the nonce blocked with no retry", async () => {
  for (const send of [() => Promise.reject("locked"), () => undefined]) {
    local.clear();
    const { view, options } = await mount();
    const invoice = (await options.source.get(sampleNonce))!;
    options.browser = noirWallet({
      async request({ method }) {
        return method === "zcash_requestAccounts" ? { shielded: invoice.address } : send();
      },
    });
    view.clickButton("Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.doesNotMatch(view.textContent, /Back to invoice|Pay with NoirWallet/);
    assertMarked();
    assert.equal((await mount()).view.querySelector(".qr"), undefined);
  }
});

test("hosted detection survives a broken getter and rechecks late or replaced providers", async t => {
  const source = new FakeInvoiceSource("UNDERPAID");
  const invoice = (await source.get(sampleNonce))!;
  t.mock.method(HttpInvoiceSource.prototype, "get", source.get.bind(source));
  let injected: unknown;
  const request = mock.fn(async ({ method }) =>
    method === "zcash_requestAccounts" ? { shielded: invoice.address } : "txid");
  const zcash = { request };
  Object.defineProperty(window, "noirwallet", { configurable: true, get() {
    if (!injected) throw Error("provider unavailable");
    return injected;
  } });
  t.after(() => {
    Reflect.deleteProperty(window, "noirwallet");
  });

  let view = hosted();
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
  view.clickButton("Show all");
  view.clickButton("Show all");
  assert.ok(view.textContent.includes("zcash:" + invoice.address));
  for (const marker of [false, "true", 1, undefined]) {
    injected = { isNoirWallet: marker, zcash };
    view = hosted();
    await setImmediate();
    assert.doesNotMatch(view.textContent, /Pay with NoirWallet/);
    view.clickButton("Check for NoirWallet");
    assert.doesNotMatch(view.textContent, /Pay with NoirWallet/);
    assert.ok(view.querySelector(".qr"));
    view.clickButton("Show all");
    view.clickButton("Show all");
    assert.ok(view.textContent.includes("zcash:" + invoice.address));
    assert.equal(view.querySelector("dialog"), undefined);
  }
  injected = { isNoirWallet: true, zcash };
  view.clickButton("Check for NoirWallet");
  const review = view.querySelector("dialog");
  assert.ok(review.open);
  assert.equal(request.mock.callCount(), 0);
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(request.mock.callCount(), 2);
  local.clear();
  request.mock.resetCalls();

  view = hosted();
  await setImmediate();
  injected = { isNoirWallet: "true", zcash };
  view.clickButton("Pay with NoirWallet");
  assert.equal(view.querySelector("dialog"), undefined);
  assert.ok(view.querySelector(".qr"));
  assert.equal(request.mock.callCount(), 0);
});

test("hosted handoff refuses an unmarked provider on Continue to wallet", async t => {
  const source = new FakeInvoiceSource();
  t.mock.method(HttpInvoiceSource.prototype, "get", source.get.bind(source));
  const request = mock.fn(async ({ method }) =>
    method === "zcash_requestAccounts" ? { shielded: sampleAddress } : "unexpected send");
  Object.assign(window, { noirwallet: { isNoirWallet: true, zcash: { request } } });
  t.after(() => {
    Reflect.deleteProperty(window, "noirwallet");
  });

  const view = hosted();
  await setImmediate();
  view.clickButton("Pay with NoirWallet");
  assert.ok(view.querySelector("dialog").open);
  Object.assign(window, { noirwallet: { zcash: { request } } });
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(request.mock.callCount(), 0);
  assert.equal(view.querySelector("h1").textContent, "NoirWallet unavailable");
  assert.equal(local.size, 0);
  view.clickButton("Back to invoice");
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
  assert.doesNotMatch(view.textContent, /Pay with NoirWallet/);
});

test("an open Noir send stays pending beyond the connection timeout", async t => {
  fakeTimers(t);
  const source = new FakeInvoiceSource();
  const { view, options, encoded } = await mount("", source);
  const send = Promise.withResolvers<string>();
  const request = mock.fn(async ({ method }) =>
    method === "zcash_requestAccounts" ? { shielded: sampleAddress } : send.promise);
  options.browser = noirWallet({ request });
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(request.mock.calls[1].arguments[0].method, "zcash_sendTransaction");

  function stillPending() {
    assert.doesNotMatch(view.textContent, /No payment was sent|Back to invoice|Pay with NoirWallet|Open in a wallet app/i);
    assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.equal(encoded.length, 1);
    assertMarked();
    assert.equal(request.mock.callCount(), 2);
  }
  stillPending();
  const read = t.mock.method(source, "get");
  setHidden(true);
  t.mock.timers.tick(source.expiresAt - Date.now() - 1);
  await setImmediate();
  stillPending();
  assert.equal(read.mock.callCount(), 0, "the send has not triggered a final refresh");
  setHidden(false);
  await setImmediate();
  stillPending();
  send.resolve("late txid");
  await setImmediate();
  stillPending();
  assert.equal(read.mock.callCount(), 2);
  t.mock.timers.tick(1);
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(view.textContent, /This page cannot confirm your payment\./);
  assertMarked();
});

test("local expiry during a send shows uncertainty even after a late wallet response", async t => {
  fakeTimers(t);
  const { view, options } = await mount();
  const invoice = (await options.source.get(sampleNonce))!;
  const send = Promise.withResolvers<string>();
  const request = mock.fn(async ({ method }) =>
    method === "zcash_requestAccounts" ? { shielded: invoice.address } : send.promise);
  options.browser = noirWallet({ request });
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(request.mock.callCount(), 2);
  setHidden(true);
  t.mock.timers.tick(invoice.expiresAt - Date.now());
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(view.textContent, /Reject any open request in your wallet, even after the deadline\./);
  send.resolve("late");
  await setImmediate();
  setHidden(false);
  await setImmediate();
  assert.match(view.textContent, /Do not send again/);
  assert.equal(view.querySelector(".qr"), undefined);
  assert.equal(view.querySelector(".pay-control"), undefined);
  assertMarked();
});

test("expiry during the connection prompt keeps the outcome unknown and the nonce blocked", async t => {
  const now = Date.now();
  fakeTimers(t, now);
  const source = new FakeInvoiceSource();
  source.expiresAt = now + 10_000;
  const { view, options } = await mount("", source);
  const accounts = Promise.withResolvers<unknown>();
  const request = mock.fn(() => accounts.promise);
  options.browser = noirWallet({ request });
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
  assert.deepEqual(request.mock.calls.map(call => call.arguments), [[{ method: "zcash_requestAccounts" }]]);

  function blocked() {
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assertMarked();
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.doesNotMatch(view.textContent, /Back to invoice|No payment was sent/);
    assert.equal(request.mock.callCount(), 1);
  }
  setHidden(true);
  t.mock.timers.tick(10_000);
  await setImmediate();
  blocked();
  t.mock.timers.tick(50_000);
  await setImmediate();
  blocked();
  accounts.resolve({ shielded: sampleAddress });
  await setImmediate();
  blocked();
});

test("a stalled connection returns to the invoice and late approval cannot send", async t => {
  fakeTimers(t);
  const { view, options } = await mount();
  const invoice = (await options.source.get(sampleNonce))!;
  const accounts = Promise.withResolvers<unknown>();
  const request = mock.fn(() => accounts.promise);
  options.browser = noirWallet({ request });
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.equal(request.mock.callCount(), 1);
  setHidden(true);
  t.mock.timers.tick(59_999);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Waiting for payment");
  assert.equal(view.querySelector(".qr"), undefined);
  assertMarked();
  t.mock.timers.tick(1);
  await setImmediate();
  assert.match(view.textContent, /connection timed out/i);
  assert.ok(view.querySelector(".qr"));
  assert.equal(local.size, 0);
  accounts.resolve({ shielded: invoice.address });
  await setImmediate();
  assert.equal(request.mock.callCount(), 1);
  view.clickButton("Pay with NoirWallet");
  assert.ok(view.querySelector("dialog").open);
});

for (const state of ["CREATED", "UNDERPAID"]) {
  test(state + " sends exactly the recipient, ZEC amount, memo and funding shown in review", async () => {
    const { view, options } = await mount("state=" + state);
    const invoice = (await options.source.get(sampleNonce))!;
    const request = mock.fn(async ({ method }) =>
      method === "zcash_requestAccounts" ? { shielded: invoice.address } : "txid");
    options.browser = noirWallet({ request });
    view.clickButton("Pay with NoirWallet");
    const review = view.querySelector("dialog");
    assertTestnetReview(review);
    const [to, memo] = review.querySelectorAll(".copy-value").map(el => el.textContent);
    const amount = review.querySelector(".value").textContent.replace(/ ZEC$/, "");
    const funding = review.textContent.match(/(Shielded) Zcash/);
    assert.ok(funding);
    assert.ok(review.textContent.includes("Connecting shares your wallet addresses with this page."));
    assert.equal(request.mock.callCount(), 0);
    view.clickButton("Continue to wallet");
    await setImmediate();
    const sent = request.mock.calls[1].arguments[0].params[0];
    assert.deepEqual(Buffer.from(sent.memo, "utf8"), Buffer.from(invoiceMemo(invoice.nonce), "utf8"));
    assert.deepEqual(request.mock.calls.map(call => call.arguments), [
      [{ method: "zcash_requestAccounts" }],
      [{ method: "zcash_sendTransaction", params: [
        { to, amount, memo, fundingSource: funding[1].toLowerCase() },
      ] }],
    ]);
  });
}

test("a reorganisation, a payout retry and a resolved review do not stop the checkout", async () => {
  for (const [from, to, title] of [
    ["CONFIRMED", "SEEN", "Payment found"], ["FAILED_PAYOUT", "SETTLING", "Paying the shop"],
    ["UNDER_REVIEW", "SEEN", "Payment found"],
  ] as const) {
    local.clear();
    const source = new FakeInvoiceSource(from);
    const { view } = await mount("", source);
    source.state = to;
    poll();
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, title);
  }
});

for (const state of ["CREATED", "UNDERPAID"] as const) {
  test(state + " at the cutoff withdraws payment and keeps following the invoice", async t => {
    const now = Date.UTC(2026, 11, 31, 23, 55);
    fakeTimers(t, now);
    const source = new FakeInvoiceSource(state);
    const { view } = await mount("", source);
    const get = t.mock.method(source, "get");
    const oldButton = view.querySelectorAll("button").find(b => b.textContent === "Open in a wallet app")!;
    const heading = () => view.querySelector("h1").textContent;
    function withdrawn() {
      assert.equal(view.querySelector(".qr"), undefined);
      assert.equal(view.querySelector(".pay-control"), undefined);
      assert.doesNotMatch(view.textContent, /zcash:/);
    }
    setHidden(true);
    t.mock.timers.tick(600_000);
    assert.equal(heading(), "Payment window closed");
    assert.equal(/0\.0400 of 0\.0412 ZEC received/.test(view.textContent), state === "UNDERPAID");
    withdrawn();

    // A clock that is set back, an outage and an old button cannot reopen payment.
    t.mock.timers.setTime(now);
    const read = source.get.bind(source);
    source.get = async () => { throw new Error("offline"); };
    setHidden(false);
    await setImmediate();
    assert.equal(heading(), "Cannot check invoice status");
    source.get = read;
    t.mock.timers.tick(6000);
    await setImmediate();
    assert.equal(heading(), "Payment window closed");
    withdrawn();
    oldButton.dispatchEvent(new Event("click"));
    assert.equal(view.querySelector("dialog"), undefined);

    for (const [next, title] of [
      ["SEEN", "Payment found"], ["UNDER_REVIEW", "Payment under review"],
      ["SEEN", "Payment found"], ["SETTLED", "Payment complete"],
    ] as const) {
      source.state = next;
      t.mock.timers.tick(30_000);
      await setImmediate();
      assert.equal(heading(), title);
      withdrawn();
    }
    t.mock.timers.tick(60_000);
    assert.equal(get.mock.callCount(), 5);
  });
}

test("a payment under review shows its reason and amount, and follows new evidence", async () => {
  const source = new FakeInvoiceSource("UNDER_REVIEW");
  const { view } = await mount("", source);
  const base = (await source.get(sampleNonce))!;
  assert.equal(base.state, "UNDER_REVIEW");
  const shown = new Set<string>();
  for (const [reason, receivedZatoshis, received, sentence] of [
    ["dropped", 0n, "0 ZEC", /payment that we saw is not on the Zcash chain/],
    ["underpaid", 4_000_000n, "0.04 ZEC", /less than the amount due/],
    ["late", 4_120_000n, "0.0412 ZEC", /reached the Zcash chain after the deadline/],
  ] as const) {
    source.get = async () => ({ ...base, reason, receivedZatoshis });
    poll();
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Payment under review");
    for (const text of [invoiceMemo(base.nonce), "support@example.com", "Do not send again"]) {
      assert.ok(view.textContent.includes(text), text);
    }
    const values = view.querySelectorAll("dd").map(node => node.textContent);
    assert.ok(values.includes(received), received);
    assert.match(view.textContent, /Order total\s*0\.0412 ZEC/);
    assert.match(view.querySelector("p").textContent, sentence);
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.equal(view.querySelector(".qr"), undefined);
    shown.add(reason);
  }
  assert.ok(view.querySelectorAll("button").some(button => button.textContent === "Check status"));
  assert.equal(shown.size, sharedStates.review_reasons.length);
});

test("a review replaces an uncertain wallet result", async () => {
  const { view, options } = await mount("wallet=unknown");
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  const review = new FakeInvoiceSource("UNDER_REVIEW");
  review.expiresAt = (await options.source.get(sampleNonce))!.expiresAt;
  options.source = review;
  poll();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment under review");
});

test("a poll withdraws payment when the clock passes the deadline before the timer", async t => {
  for (const state of ["CREATED", "UNDERPAID"]) {
    const { view, options } = await mount("state=" + state);
    const { expiresAt } = (await options.source.get(sampleNonce))!;
    assert.ok(view.querySelector(".qr"));
    const clock = t.mock.method(performance, "now", () => expiresAt);
    poll();
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Payment window closed");
    assert.equal(view.querySelector(".qr"), undefined);
    assert.doesNotMatch(view.textContent, /zcash:/);
    clock.mock.restore();
    poll();
    await setImmediate();
    assert.equal(view.querySelector(".qr"), undefined);
  }
});

test("a deadline that passes behind another view still withdraws payment", async t => {
  for (const hidden of ["outage", "declined", "opened"]) {
    local.clear();
    const { view, options } = await mount("wallet=declined");
    const source = options.source;
    const { expiresAt } = (await source.get(sampleNonce))!;
    if (hidden === "outage") options.source = { async get() { throw new Error("offline"); } };
    else {
      if (hidden === "opened") options.mobile = zip321Wallet(() => {}, async () => "testnet");
      view.clickButton(hidden === "opened" ? "Open in a wallet app" : "Pay with NoirWallet");
      view.clickButton("Continue to wallet");
      await setImmediate();
    }
    const clock = t.mock.method(performance, "now", () => expiresAt);
    poll();
    await setImmediate();
    clock.mock.restore();
    options.source = source;
    poll();
    await setImmediate();
    if (hidden === "opened") {
      assert.equal(view.querySelector(".qr"), undefined);
      view.clickButton("I did not send. Back to invoice");
      await setImmediate();
    }
    assert.equal(view.querySelector("h1").textContent, "Payment window closed", hidden);
    assert.equal(view.querySelector(".qr"), undefined);
  }
});

for (const first of ["poll", "wallet"]) {
  test(`expiry while connecting stops the send when the ${first} answers first`, async t => {
    t.mock.timers.enable({ apis: ["setTimeout"] });
    const { view, options } = await mount();
    const { expiresAt } = (await options.source.get(sampleNonce))!;
    const connected = Promise.withResolvers<void>();
    const connect = options.browser.connect.bind(options.browser);
    options.browser.connect = async () => { await connected.promise; return connect(); };
    const pay = t.mock.method(options.browser, "pay");
    view.clickButton("Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    assertMarked();
    const written = local.get(marker());
    // The clock has passed the cutoff but the deadline timer has not run.
    const clock = t.mock.method(performance, "now", () => expiresAt + 1);
    if (first === "poll") {
      poll();
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
      clock.mock.restore();
    }
    connected.resolve();
    await setImmediate();
    assert.equal(pay.mock.callCount(), 0);
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector("h1").textContent, first === "poll" ? "Unknown outcome" : "Payment window closed");
    assert.equal(local.get(marker()), first === "poll" ? written : undefined);
  });
}

test("a new start does not inherit the closed window of the previous invoice", async t => {
  const { view, options } = await mount();
  const { expiresAt } = (await options.source.get(sampleNonce))!;
  const clock = t.mock.method(performance, "now", () => expiresAt);
  poll();
  await setImmediate();
  assert.equal(view.querySelector(".qr"), undefined);
  clock.mock.restore();
  (view as unknown as ZenvoyCheckout).start(options);
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
});

test("malformed details do not let payment progress return to CREATED", async () => {
  const created = (await new FakeInvoiceSource().get(sampleNonce))!;
  for (const [state, change] of [
    ["UNDERPAID", { receivedZatoshis: -1n }],
    ["UNDER_REVIEW", { receivedZatoshis: -1n }], ["UNDER_REVIEW", { reason: "other" }], ["SETTLED", { payoutTx: "bad" }],
  ] as const) {
    for (const first of [true, false]) {
      const invalid = { ...(await new FakeInvoiceSource(state).get(sampleNonce))!, ...change,
        expiresAt: created.expiresAt } as unknown as Invoice;
      local.clear();
      const { view, options } = await mount("", { async get() { return first ? invalid : created; } });
      options.source = { async get() { return invalid; } };
      poll();
      await setImmediate();
      assert.equal(view.querySelector(".qr"), undefined);
      options.source = { async get() { return created; } };
      poll();
      await setImmediate();
      assert.match(view.textContent, /status moved backwards/i, state);
      assert.equal(view.querySelector(".qr"), undefined);
      assert.equal(view.querySelector(".pay-control"), undefined);
    }
  }
});

test("the views that end payment keep their warnings, support contact and evidence", async t => {
  const text = async (query: string) => (await mount(query)).view;
  const support = /support@example\.com/;
  for (const [state, wanted, canCheck] of [
    ["EXPIRED", [/Do not send to this invoice/, support], false],
    ["FAILED_PAYOUT", [/Do not send more\. Keep your invoice/, support], true],
    ["PAYOUT_MISMATCH", [/Do not send more\. Keep your invoice/, /payout mismatch/, support], false],
  ] as const) {
    local.clear();
    const view = await text("state=" + state);
    for (const pattern of wanted) assert.match(view.textContent, pattern, state);
    assert.equal(view.querySelectorAll("button").some(b => b.textContent === "Check status"), canCheck, state);
  }
  local.clear();
  const { view, options } = await mount();
  const { expiresAt } = (await options.source.get(sampleNonce))!;
  t.mock.method(performance, "now", () => expiresAt);
  poll();
  await setImmediate();
  for (const pattern of [/Do not send to this invoice now/, support]) assert.match(view.textContent, pattern);
  assert.ok(view.querySelectorAll("button").some(b => b.textContent === "Check status"));
});

test("a checkout that stopped on a backward status does not resume", async () => {
  const source = new FakeInvoiceSource("SEEN");
  const { view } = await mount("", source);
  for (const state of ["CREATED", "SEEN", "CONFIRMED"] as const) {
    source.state = state;
    poll();
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Payment status moved backwards", state);
  }
});

test("a late answer of a previous start is ignored", async () => {
  const { view, options } = await mount();
  for (const late of ["SETTLED", "error"]) {
    const answer = Promise.withResolvers<Invoice>();
    const checkout = view as unknown as ZenvoyCheckout;
    checkout.start({ ...options, source: { get: () => answer.promise } });
    checkout.start(options);
    await setImmediate();
    assert.ok(view.querySelector(".qr"));
    if (late === "error") answer.reject(new Error("offline"));
    else answer.resolve((await new FakeInvoiceSource("SETTLED").get(sampleNonce))!);
    await setImmediate();
    assert.ok(view.querySelector(".qr"), late);
  }
});

test("returning to a tab without a countdown leaves wallet help open", async t => {
  fakeTimers(t);
  const { view } = await mount("state=SEEN");
  view.clickButton("Wallet help");
  const dialog = view.querySelector("dialog");
  setHidden(true);
  setHidden(false);
  await setImmediate();
  assert.equal(dialog.open, true);
  assert.equal(globals.document.activeElement, dialog.querySelector("h2"));
});

test("the deadline does not redraw an invoice that no longer asks for payment", async t => {
  const { view, options } = await mount("state=SEEN");
  const { expiresAt } = (await options.source.get(sampleNonce))!;
  view.clickButton("Wallet help");
  const dialog = view.querySelector("dialog");
  t.mock.method(performance, "now", () => expiresAt);
  poll();
  await setImmediate();
  assert.equal(dialog.open, true);
});

test("a malformed record of another invoice, an unknown state or an earlier state is not remembered", async () => {
  for (const [state, change] of [
    ["SETTLED", { nonce: "another" }], ["CREATED", { state: "OTHER" }],
  ] as const) {
    const source = new FakeInvoiceSource();
    const bad = { ...(await new FakeInvoiceSource(state).get(sampleNonce))!, ...change } as unknown as Invoice;
    const { view, options } = await mount("", { async get() { return bad; } });
    assert.equal(view.querySelector("h1").textContent, "Invalid invoice");
    options.source = source;
    poll();
    await setImmediate();
    assert.ok(view.querySelector(".qr"), state);
  }
  const source = new FakeInvoiceSource("SETTLING");
  const { view, options } = await mount("", source);
  const review = { ...(await source.get(sampleNonce))!, state: "UNDER_REVIEW" } as unknown as Invoice;
  options.source = { async get() { return review; } };
  poll();
  await setImmediate();
  options.source = source;
  source.state = "SEEN";
  poll();
  await setImmediate();
  assert.match(view.textContent, /status moved backwards/i);
});

test("a click after the deadline shows the closed window at once", async t => {
  for (const [state, button] of [
    ["CREATED", "Open in a wallet app"], ["CREATED", "Pay with NoirWallet"], ["UNDERPAID", "Open in a wallet app"],
  ] as const) {
    const { view, options } = await mount("state=" + state);
    const { expiresAt } = (await options.source.get(sampleNonce))!;
    const clock = t.mock.method(performance, "now", () => expiresAt);
    view.clickButton(button);
    assert.ok(!view.querySelector(".qr"), state + " " + button);
    assert.ok(!view.querySelector("dialog"), state + " " + button);
    clock.mock.restore();
    poll();
    await setImmediate();
    assert.ok(!view.querySelector(".qr"), state + " " + button);
  }
});

function assertFrame(view: ElementStub, validated: boolean) {
  const frames = view.querySelectorAll(".frame");
  assert.equal(frames.length, 1);
  const frame = frames[0];
  assert.equal(frame.children.length, 2);
  assert.equal(frame.querySelector(".action").querySelectorAll("h1").length, 1);
  if (validated) {
    const order = frame.querySelector(".summary");
    assert.ok(order.querySelector(".amount"));
    assert.ok(order.textContent.includes("api.example.com"));
  } else {
    assert.equal(frame.querySelector(".amount"), undefined);
    assert.doesNotMatch(frame.textContent, /ZEC|tUSDT|api\.example\.com/);
  }
}

test("all invoice, recovery and loading views share the frame and only show validated terms", async () => {
  const { startDemo } = await import("../hosted/demo.ts");
  for (const state of [...states, ...recoveryScreens]) {
    const checkout = new ZenvoyCheckout();
    await startDemo(checkout, new URLSearchParams({ state }));
    await setImmediate();
    const view = checkout as unknown as ElementStub;
    assertFrame(view, !["LOADING", "EMPTY", "INVALID", "INVALID_MEMO", "OFFLINE"].includes(state));
    assert.equal(view.querySelectorAll(".advice").length, state === "UNKNOWN" ? 1 : 0, state);
    if (state === "UNKNOWN") assert.match(view.textContent, /ask the shop for a new invoice/);
    if (state === "LOADING") assert.equal(view.querySelectorAll(".skeleton").length, 2);
    assert.equal(view.querySelectorAll(".primary").length, view.querySelector(".pay-control") ? 1 : 0, state);
  }
});

test("only pinned terms survive unavailable, malformed and changed reads", async () => {
  const quote = (await new FakeInvoiceSource().get(sampleNonce))!;
  const malformed = { ...quote, state: "SETTLED" as const, invoiceKey: "bad" };
  const invalid = await mount("", { async get() { return malformed; } });
  assertFrame(invalid.view, false);
  local.clear();
  const { view, options } = await mount("", { async get() { return quote; } });
  for (const source of [
    { async get() { return null; } },
    { async get() { throw new Error("offline"); } },
    { async get() { return malformed; } },
    { async get() { return { ...quote, amountZatoshis: 1n }; } },
  ]) {
    options.source = source;
    poll();
    await setImmediate();
    assertFrame(view, true);
    assert.equal(view.querySelector(".amount").textContent, "0.0412 ZEC");
    assert.equal(view.querySelector(".pay-control"), undefined);
  }
});

test("each payable state has one primary route for the device and wallet", async t => {
  const media = Object.assign(new EventTarget(), { matches: false });
  Object.assign(window, { matchMedia: () => media });
  t.after(() => { Reflect.deleteProperty(window, "matchMedia"); });
  for (const state of states.filter(state => sharedStates.states[state].payable)) {
    for (const phone of [true, false]) {
      media.matches = phone;
      for (const wallet of ["testnet", "missing"]) {
        const { view } = await mount("state=" + state + "&wallet=" + wallet);
        const label = phone ? "Open in wallet" : wallet === "missing" ? "Open in a wallet app" : "Pay with NoirWallet";
        assert.deepEqual(view.querySelectorAll(".primary").map(b => b.textContent), [label]);
        assertTestnetButton(view, label);
        const folds = view.querySelectorAll("details");
        assert.ok(folds.every(d => !d.open && !d.querySelector(".primary")));
        assert.equal(folds.some(d => d.querySelector(".qr")), phone);
        if (phone) assert.equal(folds[0].querySelector("summary").textContent, "Pay from another device");
        else if (wallet === "testnet") assert.match(view.textContent, /Or scan with your phone/);
        else assert.match(view.textContent, /Scan with your Zcash wallet/);
        const manual = folds.find(d => d.querySelector("summary").textContent === "Pay manually")!;
        assert.equal(manual.querySelectorAll(".copy-field").length, 4);
        assert.match(manual.textContent, /Keep the memo exactly as it is\. Without it we cannot match your payment\./);
        assert.equal(view.querySelector(".amount").textContent, state === "UNDERPAID" ? "0.0012 ZEC" : "0.0412 ZEC");
        assert.equal(view.querySelector(".summary").querySelector(".reminder").textContent, "Pay only if you started this order.");
        assert.equal(!!view.querySelector("progress"), state === "UNDERPAID");
        assert.equal(view.textContent.split("api.example.com").length, 2);
        assert.doesNotMatch(view.textContent, /ZIP-321|Option 0|—/);
        view.clickButton(label);
        assert.ok(view.querySelector("dialog").open);
      }
    }
  }
});

test("buyer progress has three distinct step statuses and only live states promise updates", async () => {
  for (const [state, second, third] of [
    ["SEEN", "Waiting", "Next"], ["CONFIRMED", "Done", "Waiting"],
    ["SETTLING", "Done", "In progress"], ["SETTLED", "Done", "Done"],
  ]) {
    const { view } = await mount("state=" + state);
    assert.equal(view.querySelector("p").textContent, "Do not pay again.");
    const steps = view.querySelector(".steps").querySelectorAll("li");
    assert.deepEqual(steps.map(s => s.textContent), ["Payment foundDone", "Confirmed on Zcash" + second, "Shop paid" + third]);
    assert.deepEqual(steps.map(s => s.attributes.has("aria-current")), [false, second === "Waiting", third === "Waiting" || third === "In progress"]);
    assert.equal(view.textContent.includes("This page updates by itself"), state !== "SETTLED");
  }
});

test("clock ticks in place and announces only five and one minute warnings", async t => {
  fakeTimers(t);
  const { view, encoded } = await mount();
  const clock = view.querySelector(".countdown");
  assert.equal(clock.attributes.get("aria-live"), "off");
  assert.equal(clock.textContent, "10:00 left");
  const live = view.querySelector(".announcements");
  const writes = t.mock.setter(live, "textContent");
  setHidden(true);
  for (let second = 1; second <= 599; second++) {
    t.mock.timers.tick(1000);
    assert.equal(view.querySelector(".countdown"), clock);
    if (second === 300) assert.equal(clock.textContent, "05:00 left");
    if (second === 540) assert.equal(clock.textContent, "01:00 left");
  }
  assert.deepEqual(writes.mock.calls.map(c => c.arguments[0]), ["5 minutes left", "1 minute left"]);
  assert.equal(encoded.length, 1);
  t.mock.timers.tick(1000);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
});

test("native copy of abbreviated text also respects the full value and cutoff", async t => {
  fakeTimers(t);
  const { view, options, encoded } = await mount();
  const invoice = (await options.source.get(sampleNonce))!;
  let now = invoice.expiresAt - 1;
  t.mock.method(Date, "now", () => now);
  const [, address, memo, link] = view.querySelectorAll(".copy-value");
  function copy(node: ElementStub) {
    const values: string[] = [];
    const event = Object.assign(new Event("copy", { cancelable: true }), {
      clipboardData: { setData(type: string, value: string) {
        assert.equal(type, "text/plain");
        values.push(value);
      } },
    });
    node.dispatchEvent(event);
    assert.equal(event.defaultPrevented, true);
    return values;
  }
  assert.deepEqual(copy(address), [invoice.address]);
  assert.deepEqual(copy(link), encoded);
  now++;
  assert.deepEqual(copy(link), []);
  assert.deepEqual(copy(address), []);
  assert.deepEqual(copy(memo), [invoiceMemo(invoice.nonce)]);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
});

test("the recovery screen shows the registered support contact", async t => {
  const supportContact = "orders@shop.example";
  const registered = registry({ shop: { ...shop, supportContact } });
  t.mock.method(globalThis, "fetch", async () => Response.json({ result: "none" }));
  const view = startProduction(new ElementStub("main"), linkHash, registered)! as unknown as ElementStub;
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Invoice not found");
  assert.ok(view.textContent.includes(supportContact));
});

test("unlisted shops and bad links keep the unavailable screen and ask nobody", async t => {
  const get = t.mock.method(HttpInvoiceSource.prototype, "get", async () => null);
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json({ result: "none" }));
  const encode = (text: string) => Buffer.from(text).toString("base64url");
  const base = "#1.shop.N.";
  const bad = [
    "#1.other.N.Lw", "#1.constructor.N.Lw", "#1.__proto__.N.Lw", "#2.shop.N.Lw",
    "#1.shop.N", "#1.shop.N.Lw.extra", "#1..N.Lw", "#1.shop..Lw", base,
    base + "Lw==", base + "Lx", base + "Lw+", base + "Lw%", base + "L_8",
    ...["//other", "relative", "/café?b=2&a=1", "/a b", "/a\\b", "/x#y", "/\n", "/\u0000", "/\u007f", "/\u0085", "/" + "x".repeat(8192)]
      .map(target => base + encode(target)),
    ...["x".repeat(65), "x!"].map(nonce => "#1.shop." + nonce + ".Lw"),
  ];
  for (const hash of bad) {
    const main = new ElementStub("main");
    main.textContent = "Checkout unavailable";
    startProduction(main, hash, shops);
    assert.equal(main.textContent, "Checkout unavailable");
  }
  assert.equal(fetch.mock.callCount(), 0);
  assert.equal(get.mock.callCount(), 0);
  for (const size of [1, 22, 64]) {
    const nonce = "x".repeat(size);
    const target = size === 64 ? "/" + "a".repeat(8191) : "/caf%C3%A9?b=2&a=1";
    const hash = "#1.shop." + nonce + "." + encode(target);
    assert.ok(startProduction(new ElementStub("main"), hash, shops));
    assert.equal(get.mock.calls.at(-1)!.arguments[0], nonce);
  }
  await setImmediate();
});

test("a fixed wall clock offset does not change payment time and a new read updates the clock in place", async t => {
  const invoice = (await new FakeInvoiceSource().get(sampleNonce))!;
  let elapsed = 0;
  const server = 1_800_000_000_000;
  let serverTimeMs = server;
  t.mock.method(performance, "now", () => elapsed);
  const wall = t.mock.method(Date, "now", () => server + 1_000_000);
  const source = { async get() {
    return { ...invoice, requestedAt: { mono: elapsed, wall: Date.now() }, expiresAt: server + 30_000, serverTimeMs };
  } };
  const { view } = await mount("", source);
  assert.equal(view.querySelector(".countdown").textContent, "00:30 left");
  view.clickButton("Pay with NoirWallet");
  const dialog = view.querySelector("dialog");
  elapsed = 1_000;
  serverTimeMs += 25_000;
  poll();
  await setImmediate();
  assert.equal(view.querySelector(".countdown").textContent, "00:05 left");
  assert.equal(dialog.open, true);
  wall.mock.mockImplementation(() => 0);
  elapsed += 5_000;
  poll();
  await setImmediate();
  assert.equal(dialog.open, false);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
  assert.equal(view.querySelector(".qr"), undefined);
  serverTimeMs = server + 30_000;
  assert.equal((await mount("", source)).view.querySelector(".qr"), undefined);
  serverTimeMs = server;
  assert.ok((await mount("", source)).view.querySelector(".qr"));
});

test("the local HTTP shop serves all shared states to the production checkout", { timeout: 10_000 }, async t => {
  let current: State = "CREATED";
  const { origin, calls } = await serveShop(t, () => answer(current));
  const localShops = registry({ shop: { ...shop, origin } }, true);
  const titles: Record<State, string> = {
    CREATED: "Scan with your Zcash wallet", UNDERPAID: "Amount still due", SEEN: "Payment found",
    CONFIRMED: "Confirmed on Zcash", UNDER_REVIEW: "Payment under review", SETTLING: "Paying the shop",
    FAILED_PAYOUT: "Payment received, shop payout failed", SETTLED: "Payment complete",
    PAYOUT_MISMATCH: "Payment received, payout mismatch", EXPIRED: "Invoice expired",
  };
  for (const state of Object.keys(sharedStates.states) as State[]) {
    local.clear();
    current = state;
    const view = startProduction(new ElementStub("main"), linkHash, localShops)! as unknown as ElementStub;
    while (view.querySelector("h1").textContent === "Retrieving your invoice") await setImmediate();
    assert.equal(view.querySelector("h1").textContent, titles[state], state);
    assert.equal(!!view.querySelector(".pay-control"), sharedStates.states[state].payable);
    assert.ok(view.textContent.includes(shop.name));
    if (state === "SETTLED") {
      assert.equal(view.querySelector("a"), undefined);
      assert.ok(view.textContent.includes("123456.789012345678901234 tUSDT"));
      assert.ok(view.textContent.includes(answer().invoice_key));
    }
  }
  assert.equal(calls.length, Object.keys(sharedStates.states).length);
  for (const { method, path, headers, body } of calls) {
    assert.equal(method, "POST");
    assert.equal(path, "/.zenvoy/v1/invoice");
    assert.equal(headers["content-type"], "application/json");
    assert.equal(body, JSON.stringify({ nonce: sampleNonce }));
    assert.doesNotMatch(JSON.stringify(headers), /zenvoy-|authorization|cookie|referer|secret|api.key|[a-f0-9]{64}/i);
  }
});

test("a shop cannot substitute the recipient, nonce or network or restore payment on the next poll", async t => {
  let body = answer();
  t.mock.method(globalThis, "fetch", async () => Response.json(body));
  for (const change of [
    { payTo: "utest1dfkshvmgz9pnclw7u5dqlqlxuucfzdjyemql97h52cn34t4phtxv7ne658hnen39wjzdg7erpnxl2dvamvxe0p9ddacq57ffjwnvtq73c2h78x354szr9spy9tn7qn9f7dqgs79c84x" },
    { network: "zcash:mainnet" }, { extra: { memoBinding: { version: 1, nonce: "other" } } },
  ]) {
    Object.assign(body.challenge, change);
    const view = hosted();
    await setImmediate();
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector(".pay-control"), undefined);
    body = answer();
    poll();
    await setImmediate();
    assert.equal(view.querySelector(".pay-control"), undefined);
  }
});

for (const when of ["first read", "poll"]) {
  for (const next of ["CREATED", "UNDERPAID"] as const) {
    test(`malformed UNDERPAID on ${when} followed by valid ${next}`, async t => {
      const invalid = { ...answer("UNDERPAID"), server_time_ms: -1 };
      invalid.challenge.amount = "200000000";
      let body = when === "first read" ? invalid : answer();
      t.mock.method(globalThis, "fetch", async () => Response.json(body));
      const { view, encoded } = await mount("", new HttpInvoiceSource(shop));
      if (when === "poll") {
        assert.ok(view.querySelector(".qr"));
        encoded.length = 0;
        body = invalid;
        poll();
        await setImmediate();
      }
      assert.equal(view.querySelector("h1").textContent, "Invalid invoice");
      assert.equal(view.querySelector(".amount")?.textContent, when === "first read" ? undefined : "1 ZEC");
      assert.doesNotMatch(view.textContent, /utest1|x402:|received/);
      assert.deepEqual(encoded, []);
      noRequest(view);

      body = answer(next);
      view.clickButton("Check status");
      await setImmediate();
      if (next === "CREATED") {
        assert.equal(view.querySelector("h1").textContent, "Payment status moved backwards");
        noRequest(view);
        assert.deepEqual(encoded, []);
      } else {
        assert.match(view.textContent, /Pay only the difference with the same memo/);
        const memo = Buffer.from(invoiceMemo(sampleNonce)).toString("base64url");
        assert.deepEqual(encoded, [`zcash:${sampleAddress}?amount=0.99999999&memo=${memo}`]);
      }
    });
  }
}

test("malformed UNDERPAID after SEEN still allows confirmation on the next poll", async t => {
  let body = answer("SEEN");
  t.mock.method(globalThis, "fetch", async () => Response.json(body));
  const view = hosted();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment found");

  body = { ...answer("UNDERPAID"), server_time_ms: -1 };
  poll();
  await setImmediate();
  body = answer("CONFIRMED");
  poll();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Confirmed on Zcash");
});

test("a failed HTTP read preserves the pinned terms and a malformed review still ends payment", async t => {
  let response = () => Response.json(answer());
  t.mock.method(globalThis, "fetch", async () => response());
  for (const review of [false, true]) {
    response = () => Response.json(answer());
    const view = hosted();
    await setImmediate();
    assert.ok(view.querySelector(".pay-control"));
    response = () => review
      ? Response.json({ ...answer("UNDER_REVIEW"), reason: "<script>" })
      : new Response("", { status: 503 });
    poll();
    await setImmediate();
    assert.equal(view.querySelector(".pay-control"), undefined);
    assert.doesNotMatch(view.textContent, /<script>/);
    response = () => Response.json(review ? answer() : { ...answer(), payout_amount: "1" });
    poll();
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, review ? "Payment status moved backwards" : "This invoice changed");
    assert.equal(view.querySelector(".pay-control"), undefined);
  }
});

function startWallet(view: ElementStub) {
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
}

function noRequest(view: ElementStub) {
  assert.equal(view.querySelector(".pay-control"), undefined);
  assert.equal(view.querySelector(".qr"), undefined);
  assert.doesNotMatch(view.textContent, /zcash:|Copy payment link|Open in a wallet app/);
}

for (const result of ["SEEN", "offline", "timeout", "cancelled", "payable"]) {
  test("the read after connection checks the invoice while hidden: " + result, async t => {
    fakeTimers(t);
    const source = new FakeInvoiceSource();
    const { view, options } = await mount("", source);
    const connected = Promise.withResolvers<void>();
    const connect = t.mock.method(options.browser, "connect", () => connected.promise);
    t.mock.method(options.browser, "network", async () => "testnet");
    const pay = t.mock.method(options.browser, "pay", async () => ({ txid: "sent" }));
    startWallet(view);
    await setImmediate();
    assert.equal(connect.mock.callCount(), 1);
    assertMarked();
    const get = t.mock.method(source, "get");
    const slow = Promise.withResolvers<Invoice | null>();
    setHidden(true);
    t.mock.timers.tick(6000);
    assert.equal(get.mock.callCount(), 0);
    if (result === "SEEN") source.state = "SEEN";
    if (result === "offline") get.mock.mockImplementationOnce(async () => { throw Error(); });
    if (result === "cancelled" || result === "timeout") get.mock.mockImplementationOnce(() => slow.promise);
    connected.resolve();
    await setImmediate();
    assert.equal(get.mock.callCount(), 1);
    if (result === "cancelled" || result === "timeout") {
      assert.equal(pay.mock.callCount(), 0);
      if (result === "cancelled") {
        setHidden(false);
        setHidden(true);
      } else t.mock.timers.tick(10_000);
      await setImmediate();
      assert.ok(get.mock.calls[0].arguments[1].aborted);
      slow.resolve(await new FakeInvoiceSource().get(sampleNonce));
      await setImmediate();
    }
    assert.equal(pay.mock.callCount(), result === "payable" ? 1 : 0);
    t.mock.timers.tick(6000);
    assert.equal(get.mock.callCount(), 1);
    noRequest(view);
    if (result === "SEEN") assert.equal(view.querySelector("h1").textContent, "Payment found");
    else if (result === "payable") assertMarked();
    else {
      assert.equal(local.size, 0);
      assert.match(view.textContent, /No payment was sent/);
      setHidden(false);
      await setImmediate();
      assert.ok(view.querySelector(".qr"));
      assert.match(view.textContent, /No payment was sent/);
      startWallet(view);
      await setImmediate();
      assert.equal(pay.mock.callCount(), 1);
    }
  });
}

test("the read after network detection replaces an unfinished poll", async t => {
  fakeTimers(t);
  const source = new FakeInvoiceSource();
  const { view, options } = await mount("", source);
  const network = Promise.withResolvers<string>();
  t.mock.method(options.browser, "network", () => network.promise);
  const pay = t.mock.method(options.browser, "pay");
  startWallet(view);
  await setImmediate();
  const previous = await source.get(sampleNonce);
  const get = t.mock.method(source, "get");
  const slow = Promise.withResolvers<Invoice | null>();
  get.mock.mockImplementationOnce(() => slow.promise);
  t.mock.timers.tick(3000);
  assert.equal(get.mock.callCount(), 1);
  source.state = "UNDERPAID";
  network.resolve("testnet");
  await setImmediate();
  assert.ok(get.mock.calls[0].arguments[1].aborted);
  slow.resolve(previous);
  await setImmediate();
  assert.equal(pay.mock.callCount(), 0);
  assert.equal(view.querySelector("h1").textContent, "Amount still due");
  assert.equal(local.has(marker()), false);
});

for (const [reason, warning] of [
  ["changed terms", "This invoice changed."],
  ["a backward state", "Payment status moved backwards."],
]) {
  test("the final read stops payment and keeps the marker on " + reason, async t => {
    const source = new FakeInvoiceSource("UNDERPAID");
    const { view, options } = await mount("", source);
    const network = Promise.withResolvers<string>();
    t.mock.method(options.browser, "network", () => network.promise);
    const pay = t.mock.method(options.browser, "pay");
    startWallet(view);
    await setImmediate();
    assertMarked();
    const written = local.get(marker());
    if (reason === "changed terms") source.expiresAt++;
    else source.state = "CREATED";
    network.resolve("testnet");
    await setImmediate();
    assert.equal(pay.mock.callCount(), 0);
    assert.ok(view.textContent.includes(warning));
    assert.equal(local.get(marker()), written);
    noRequest(view);
    const reload = await mount("", source);
    assert.equal(reload.view.querySelector("h1").textContent, "Unknown outcome");
    assert.deepEqual(reload.encoded, []);
    noRequest(reload.view);
  });
}

test("Unknown outcome limits new invoice advice to payers who have never sent anything for this invoice", async () => {
  const { view } = await mount("wallet=unknown");
  startWallet(view);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(view.textContent, /If you have never sent anything for this invoice, ask the shop for a new invoice and do not pay this one again\./);
  assert.doesNotMatch(view.textContent, /another browser/);
});

for (const state of ["OFFLINE", "EMPTY"]) {
  test("a stored marker offers no new invoice when the first read is " + state, async () => {
    local.set(marker(), String(Date.now()));
    const { view } = await mount("state=" + state);
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.doesNotMatch(view.textContent, /new invoice/i);
    noRequest(view);
  });
}

test("a stored marker offers a new invoice for a valid EXPIRED answer", async () => {
  local.set(marker(), String(Date.now()));
  const { view } = await mount("state=EXPIRED");
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(view.textContent, /ask the shop for a new invoice/);
  noRequest(view);
});

test("Unknown outcome drops new invoice advice when a partial payment arrives and keeps it off after reload", async () => {
  const source = new FakeInvoiceSource();
  const { view } = await mount("wallet=unknown", source);
  startWallet(view);
  await setImmediate();
  assert.match(view.textContent, /new invoice/);
  const check = view.querySelector("button");
  check.focus();
  source.state = "UNDERPAID";
  view.clickButton("Check status");
  await setImmediate();
  assert.equal(globals.document.activeElement, check);
  for (const screen of [view, (await mount("", source)).view]) {
    assert.equal(screen.querySelector("h1").textContent, "Unknown outcome");
    assert.match(screen.textContent, /Do not send again/);
    assert.doesNotMatch(screen.textContent, /new invoice/i);
  }
});

test("Check status reports expiry once and explains subsequent checks without another read", async t => {
  local.set(marker(), String(Date.now()));
  const source = new FakeInvoiceSource();
  const reads = t.mock.method(source, "get");
  const { view } = await mount("", source);
  const assertUnchanged = trackUnknown(t, view);
  source.state = "EXPIRED";
  view.clickButton("Check status");
  await setImmediate();
  assert.equal(reads.mock.callCount(), 2);
  assertUnchanged("Invoice expired.");

  view.clickButton("Check status");
  await setImmediate();
  assert.equal(reads.mock.callCount(), 2);
  assertUnchanged("Invoice expired. This page no longer checks it.");
});

const noChange = /Checked at .* UTC\. No change\./;
const partialPayment = "The shop reports a partial payment.";

for (const state of ["EXPIRED", "UNDERPAID"] as const) {
  test(`Check status reports ${state} after a background read`, async t => {
    fakeTimers(t);
    local.set(marker(), String(Date.now()));
    const source = new FakeInvoiceSource();
    const reads = t.mock.method(source, "get");
    const { view } = await mount("", source);
    const assertUnchanged = trackUnknown(t, view);
    source.state = state;
    await nextRead(t, () => reads.mock.callCount(), 3000);
    assertUnchanged();
    view.clickButton("Check status");
    await setImmediate();
    if (state === "EXPIRED") {
      assert.equal(reads.mock.callCount(), 2);
      return assertUnchanged("Invoice expired. This page no longer checks it.");
    }
    assertUnchanged(partialPayment);
    view.clickButton("Check status");
    await setImmediate();
    assertUnchanged(noChange);
  });
}

function trackUnknown(t: TestContext, view: ElementStub) {
  const heading = view.querySelector("h1");
  const check = view.querySelector("button");
  check.focus();
  const announcements = t.mock.setter(view.querySelector(".announcements"), "textContent");
  return (expected?: string | RegExp) => {
    assert.equal(globals.document.activeElement, check);
    assert.equal(view.querySelector("button"), check);
    assert.equal(view.querySelector("h1"), heading);
    assert.equal(heading.textContent, "Unknown outcome");
    const feedback = view.querySelector(".feedback").textContent;
    if (typeof expected === "string") assert.equal(feedback, expected);
    else if (expected) assert.match(feedback, expected);
    assert.deepEqual(announcements.mock.calls.map(call => call.arguments[0]), expected ? [feedback] : []);
    announcements.mock.resetCalls();
    noRequest(view);
  };
}

for (const storage of ["working", "unavailable"]) {
  async function unknownOutcome(t: TestContext, body: object | null = answer()) {
    if (storage === "working") local.set(marker("shop"), String(Date.now()));
    else t.mock.method(globals.window.localStorage, "getItem", () => { throw Error(); });
    const reads = t.mock.method(globalThis, "fetch", async () => body ? Response.json(body) : new Response(null, { status: 503 }));
    const view = hosted();
    await setImmediate();
    async function check(next: object | null) {
      body = next;
      view.clickButton("Check status");
      await setImmediate();
    }
    return { view, check, reads };
  }

  for (const [received, expected] of [
    ["1", partialPayment],
    ["100000000", "The shop is checking your payment."],
  ] as const) {
    test(`Two Check status clicks share one read and announce ${received} received once with storage ${storage}`, async t => {
      const { view, check, reads } = await unknownOutcome(t);
      const assertUnchanged = trackUnknown(t, view);
      const payment = { ...answer("UNDERPAID"), received };
      const first = check(payment);
      view.clickButton("Check status");
      await first;
      assert.equal(reads.mock.callCount(), 2); // Initial load and one shared read.
      assertUnchanged(expected);
      await check(payment);
      assert.equal(reads.mock.callCount(), 3);
      assertUnchanged(noChange);
    });
  }

  for (const [from, to, expected] of [
    ["1", "0", noChange],
    ["2", "1", "The shop is checking your payment."],
  ] as const) {
    test(`Check status when received drops from ${from} to ${to} with storage ${storage}`, async t => {
      const { view, check } = await unknownOutcome(t);
      const assertUnchanged = trackUnknown(t, view);
      await check({ ...answer("UNDERPAID"), received: from });
      assertUnchanged(partialPayment);
      await check({ ...answer("UNDERPAID"), received: to });
      assertUnchanged(expected);
    });
  }

  test(`Check status reports the same partial payment again after an offline check with storage ${storage}`, async t => {
    const { view, check } = await unknownOutcome(t);
    const assertUnchanged = trackUnknown(t, view);
    const payment = answer("UNDERPAID");
    await check(payment);
    assertUnchanged(partialPayment);
    await check(null);
    assertUnchanged("Cannot check invoice status.");
    await check(payment);
    assertUnchanged(partialPayment);
  });

  for (const [received, expected] of [
    ["0", noChange],
    ["1", partialPayment],
    ["100000000", "The shop is checking your payment."],
    ["100000001", "The shop is checking your payment."],
  ] as const) {
    test(`Check status for UNDERPAID with ${received} received and storage ${storage}`, async t => {
      const { view, check } = await unknownOutcome(t);
      const assertUnchanged = trackUnknown(t, view);
      await check({ ...answer("UNDERPAID"), received });
      assertUnchanged(expected);
    });
  }

  test(`Check status reports a new or changed partial payment with storage ${storage}`, async t => {
    const { view, check } = await unknownOutcome(t);
    const assertUnchanged = trackUnknown(t, view);
    await check(answer("UNDERPAID"));
    assertUnchanged(partialPayment);
    await check(answer("UNDERPAID"));
    assertUnchanged(noChange);
    await check({ ...answer("UNDERPAID"), received: "2" });
    assertUnchanged(partialPayment);
  });

  for (const [first, state] of [
    ["CREATED", "EXPIRED"], ["offline", "EXPIRED"], ["offline", "UNDERPAID"], ["offline", "CREATED"],
  ] as const) {
    test(`Unknown outcome updates advice in place from ${first} to ${state} with storage ${storage}`, async t => {
      const pending = fakeTimers(t);
      const { view, check } = await unknownOutcome(t, first === "offline" ? null : answer());
      if (storage === "unavailable") assert.match(view.textContent, /another browser/i);
      else if (first === "offline") assert.doesNotMatch(view.textContent, /new invoice/i);
      else assert.match(view.textContent, /new invoice/i);
      const assertUnchanged = trackUnknown(t, view);
      await check(answer(state));
      assertUnchanged(state === "EXPIRED" ? "Invoice expired." : state === "UNDERPAID" ? partialPayment : noChange);
      assert.equal(view.querySelector(".amount").textContent, "1 ZEC");
      const browser = storage === "unavailable" && state === "CREATED";
      const invoice = storage === "working" && state !== "UNDERPAID";
      assert.equal(view.textContent.match(/another browser/gi)?.length ?? 0, browser ? 1 : 0);
      assert.equal(view.textContent.match(/new invoice/gi)?.length ?? 0, invoice ? 1 : 0);
      assert.equal(pending.size, state === "EXPIRED" ? 0 : browser ? 2 : 1);
      if (browser) {
        setHidden(true);
        t.mock.timers.tick(30_000);
        assert.doesNotMatch(view.textContent, /another browser/i);
      }
    });
  }

  for (const state of ["UNDERPAID", "SEEN", "CONFIRMED", "UNDER_REVIEW", "EXPIRED"] as const) {
    for (const when of ["first read", "poll"]) {
      test(`Unknown outcome after malformed ${state} on ${when} with storage ${storage}`, async t => {
        const invalid = { ...answer(state), server_time_ms: -1 };
        const { view, check } = await unknownOutcome(t, when === "first read" ? invalid : answer());
        if (when === "poll") {
          assert.match(view.textContent, storage === "working" ? /new invoice/i : /another browser/i);
          await check(invalid);
        }
        assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
        assert.doesNotMatch(view.textContent, /another browser/i);
        assert.equal(/new invoice/i.test(view.textContent), state === "EXPIRED" && when === "poll" && storage === "working");
        noRequest(view);
        await check(answer());
        assert.match(view.textContent, /Payment status moved backwards/);
        noRequest(view);
      });
    }
  }

  for (const [reason, warning] of [
    ["changed", /This invoice changed/],
    ["regressed", /Payment status moved backwards/],
  ] as const) {
    test(`Unknown outcome gives no advice after a ${reason} answer with storage ${storage}`, async t => {
      const { view, check } = await unknownOutcome(t);
      if (reason === "regressed") {
        // Remember expiry without a valid final record ending the polls.
        await check({ ...answer("EXPIRED"), server_time_ms: -1 });
        await check(answer());
      } else await check({ ...answer(), payout_amount: "1" });
      assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
      assert.match(view.textContent, warning);
      assert.doesNotMatch(view.textContent, /new invoice|another browser/i);
      noRequest(view);
    });
  }
}

test("Unknown outcome offers only Check status and never restores a pay action", async () => {
  local.set(marker(), String(Date.now()));
  for (const state of ["CREATED", "UNDERPAID"]) {
    const { view, encoded } = await mount("state=" + state);
    function assertBlocked() {
      assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
      assert.deepEqual(view.querySelectorAll("button").map(button => button.textContent), ["Check status"]);
      assert.deepEqual(encoded, []);
      noRequest(view);
    }
    assertBlocked();
    view.clickButton("Check status");
    await setImmediate();
    assertBlocked();
  }
});

test("another tab sees the unknown outcome after the first closes and no stored data contains the nonce", async t => {
  fakeTimers(t);
  const first = await mount("wallet=unknown");
  const session = globals.window.sessionStorage;
  startWallet(first.view);
  await setImmediate();
  assert.equal(first.view.querySelector("h1").textContent, "Unknown outcome");
  assert.equal(session.length, 0);
  assert.equal(local.size, 1);
  assert.equal(local.get(marker()), String(Date.now()));
  for (const [key, value] of local) {
    assert.ok(!key.includes(sampleNonce));
    assert.ok(!value.includes(sampleNonce));
  }
  first.view.remove();
  (first.view as unknown as ZenvoyCheckout).disconnectedCallback();
  assert.equal(storageListeners.size, 0);
  globals.window.sessionStorage = storage();
  const source = new FakeInvoiceSource();
  const second = await mount("", source);
  assert.equal(second.view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(second.view.textContent, /never sent anything for this invoice, ask the shop for a new invoice/);
  assert.doesNotMatch(second.view.textContent, /I did not send/);
  assert.deepEqual(second.encoded, []);
  noRequest(second.view);
  source.state = "SEEN";
  second.view.clickButton("Check status");
  await setImmediate();
  assert.equal(second.view.querySelector("h1").textContent, "Payment found");
});

test("an open tab closes review on a storage event and follows the invoice", async t => {
  fakeTimers(t);
  const source = new FakeInvoiceSource();
  const second = await mount("", source);
  const [notify] = storageListeners;
  assert.ok(notify);
  second.view.clickButton("Pay with NoirWallet");
  globals.window.sessionStorage = storage();
  const first = await mount("wallet=unknown");
  startWallet(first.view);
  await setImmediate();
  const updated = (key: string) => notify({ key, newValue: local.get(marker()) } as StorageEvent);
  updated(marker("other"));
  assert.ok(second.view.querySelector("dialog").open);
  updated(marker());
  assert.equal(second.view.querySelector("dialog"), undefined);
  assert.equal(second.view.querySelector("h1").textContent, "Unknown outcome");
  noRequest(second.view);
  assert.doesNotMatch(second.view.textContent, /before paying/);
  source.state = "SETTLED";
  t.mock.timers.tick(3000);
  await setImmediate();
  assert.equal(second.view.querySelector("h1").textContent, "Payment complete");
});

test("a marker written during review is checked before writing even without an event", async t => {
  fakeTimers(t);
  const { view, options } = await mount();
  const connect = t.mock.method(options.browser, "connect");
  startWallet(view);
  const written = String(Date.now() - 1);
  local.set(marker(), written);
  await setImmediate();
  assert.equal(connect.mock.callCount(), 0);
  assert.equal(local.get(marker()), written);
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  noRequest(view);
});

test("clearing a wallet request leaves a replacement marker in place", async t => {
  fakeTimers(t);
  const { view, options } = await mount();
  const network = Promise.withResolvers<string>();
  t.mock.method(options.browser, "network", () => network.promise);
  startWallet(view);
  await setImmediate();
  assert.equal(local.get(marker()), String(Date.now()));
  t.mock.timers.tick(1);
  const replacement = String(Date.now());
  local.set(marker(), replacement);
  network.resolve("mainnet");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Switch to testnet");
  assert.equal(local.get(marker()), replacement);
});

test("checkout waits for the marker lookup before offering payment", async t => {
  fakeTimers(t);
  const hash = Promise.withResolvers<ArrayBuffer>();
  crypto.subtle.digest.mock.mockImplementationOnce(() => hash.promise);
  const { view, encoded } = await mount();
  noRequest(view);
  assert.deepEqual(encoded, []);
  local.set(marker(), String(Date.now()));
  hash.resolve(createHash("sha256").update(":" + sampleNonce).digest().buffer);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.deepEqual(encoded, []);
  noRequest(view);
});

test("only markers at least 24 hours old expire on start", async t => {
  fakeTimers(t);
  const day = 86_400_000;
  for (const value of ["", "bad", "1.5", String(Date.now() + 1), String(Date.now() - day + 1)]) {
    local.set(marker(), value);
    const { view, encoded } = await mount();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.deepEqual(encoded, []);
    assert.equal(local.get(marker()), value);
  }
  local.set(marker(), String(Date.now() - day));
  local.set(marker("other"), "1");
  local.set("another-app", "1");
  assert.ok((await mount()).view.querySelector(".pay-control"));
  assert.deepEqual([...local], [["another-app", "1"]]);
});

test("Unknown outcome suggests another browser only for an unpaid invoice when payment state cannot be saved", async t => {
  const fail = () => { throw Error(); };
  for (const failure of ["hash", "read", "write"]) {
    if (failure === "hash") crypto.subtle.digest.mock.mockImplementationOnce(fail);
    if (failure === "read") t.mock.method(globals.window.localStorage, "getItem", fail, { times: 1 });
    const { view } = await mount();
    if (failure === "write") {
      t.mock.method(globals.window.localStorage, "setItem", fail);
      startWallet(view);
      await setImmediate();
    }
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.match(view.textContent, /This browser cannot save the payment state, so open the shop's link in another browser only if you have never sent anything for this invoice\./);
    assert.doesNotMatch(view.textContent, /new invoice/i);
    noRequest(view);
  }
});

test("five status checks with unavailable storage keep one deadline and one poll", async t => {
  const pending = fakeTimers(t);
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error(); });
  const { view } = await mount();
  assert.match(view.textContent, /another browser/i);
  for (let i = 0; i < 5; i++) {
    view.clickButton("Check status");
    await setImmediate();
  }
  assert.equal(pending.size, 2);
});

test("unavailable storage offers another browser while the first read is offline", async t => {
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error(); });
  const { view } = await mount("state=OFFLINE");
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(view.textContent, /another browser/i);
  assert.doesNotMatch(view.textContent, /new invoice/i);
  noRequest(view);
});

test("unavailable storage offers neither recovery option for an already closed CREATED invoice", async t => {
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error(); });
  const { view } = await mount("state=CLOSED");
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.doesNotMatch(view.textContent, /new invoice|another browser/i);
  noRequest(view);
});

for (const state of ["UNDERPAID", "EXPIRED"] as const) {
  for (const when of ["first read", "poll"]) {
    test(`unavailable storage offers no other browser or payment for ${state} on ${when}`, async t => {
      t.mock.method(globals.window.localStorage, "getItem", () => { throw Error(); });
      const source = new FakeInvoiceSource(when === "first read" ? state : "CREATED");
      const { view, encoded } = await mount("", source);
      if (when === "poll") {
        assert.match(view.textContent, /another browser/i);
        source.state = state;
        poll();
        await setImmediate();
      }
      assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
      assert.doesNotMatch(view.textContent, /another browser|new invoice/i);
      assert.deepEqual(encoded, []);
      noRequest(view);
    });
  }
}

for (const when of [
  "at the deadline", "on tab return", "on Check status after sleep", "on Check status after a partial payment",
]) {
  test(`unavailable storage drops browser advice in place ${when}`, async t => {
    const pending = fakeTimers(t);
    t.mock.method(globals.window.localStorage, "getItem", () => { throw Error(); });
    const source = new FakeInvoiceSource();
    source.expiresAt = Date.now() + 1000;
    const { view } = await mount("", source);
    assert.match(view.textContent, /another browser/i);
    const assertUnchanged = trackUnknown(t, view);

    if (when === "at the deadline") t.mock.timers.tick(1000);
    else if (when === "on tab return") {
      setHidden(true);
      t.mock.timers.setTime(source.expiresAt);
      t.mock.method(source, "get", () => new Promise(() => {}));
      setHidden(false);
    } else {
      if (when === "on Check status after sleep") t.mock.timers.setTime(source.expiresAt);
      else source.state = "UNDERPAID";
      view.clickButton("Check status");
    }
    await setImmediate();

    assert.doesNotMatch(view.textContent, /another browser|new invoice/i);
    assertUnchanged(when === "on Check status after a partial payment" ? partialPayment
      : when === "on Check status after sleep" ? noChange : undefined);
    assert.equal(pending.size, 1, "only the next poll or the in-flight read timeout remains");
  });
}

test("missing hashing or storage keeps payment blocked", async t => {
  fakeTimers(t);
  const fail = () => { throw Error(); };
  for (const unavailable of ["hash", "storage"]) {
    if (unavailable === "hash") crypto.subtle.digest.mock.mockImplementationOnce(fail);
    else t.mock.method(globals.window.localStorage, "getItem", fail);
    const { view, encoded } = await mount();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.deepEqual(encoded, []);
    noRequest(view);
  }
});

test("an answer delayed past the deadline never offers payment", async t => {
  fakeTimers(t);
  const slow = Promise.withResolvers<Response>();
  t.mock.method(globalThis, "fetch", () => slow.promise);
  const { view, encoded } = await mount("", new HttpInvoiceSource(shop));
  t.mock.timers.tick(4000);
  const body = answer();
  slow.resolve(Response.json({ ...body, closes_at_ms: body.server_time_ms + 3000 }));
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
  noRequest(view);
  assert.deepEqual(encoded, []);
});

test("a repeated server time cannot move the earliest deadline later", async t => {
  fakeTimers(t);
  const body = answer("UNDERPAID");
  body.closes_at_ms = body.server_time_ms + 10_000;
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json(body));
  const view = hosted();
  await setImmediate();
  for (const remaining of ["00:07 left", "00:04 left", "00:01 left"]) {
    body.received = String(Number(body.received) + 1);
    await nextRead(t, () => fetch.mock.callCount(), 3000);
    assert.equal(view.querySelector(".countdown").textContent, remaining);
  }
  t.mock.timers.tick(1000);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
  noRequest(view);
});

test("sleep after a second read with more time closes payment at the first cutoff", async t => {
  const start = Date.now();
  fakeTimers(t, start, () => Math.min(Date.now() - start, 3000));
  const body = answer("UNDERPAID");
  body.closes_at_ms = body.server_time_ms + 5000;
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json(body));
  const view = hosted();
  await setImmediate();
  // The balance changes, but the shop still reports five seconds left.
  body.received = "2";
  await nextRead(t, () => fetch.mock.callCount(), 3000);
  assert.equal(view.querySelector(".countdown").textContent, "00:02 left");
  t.mock.timers.tick(1999);
  assert.ok(view.querySelector(".pay-control"));
  t.mock.timers.tick(1);
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
  noRequest(view);
});

test("sleep counts and moving the wall clock back cannot add time", async t => {
  let elapsed = 0;
  fakeTimers(t, Date.now(), () => elapsed);
  t.mock.method(globalThis, "fetch", async () => Response.json(answer()));
  const view = hosted();
  await setImmediate();
  setHidden(true);
  const initial = Date.now();
  t.mock.timers.setTime(initial + 25_000);
  setHidden(false);
  assert.equal(view.querySelector(".countdown").textContent, "00:05 left");
  await setImmediate();
  setHidden(true);
  t.mock.timers.setTime(initial - 10_000);
  elapsed = 5000;
  setHidden(false);
  assert.equal(view.querySelector("h1").textContent, "Payment window closed");
  noRequest(view);
});

test("SETTLED with an extra challenge field still ends payment before CREATED", async t => {
  fakeTimers(t);
  const settled = answer("SETTLED");
  let body: object = { ...settled, challenge: { ...settled.challenge, future: true } };
  const fetch = t.mock.method(globalThis, "fetch", async () => Response.json(body));
  const view = hosted();
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Invalid invoice");
  body = answer();
  view.clickButton("Check status");
  await setImmediate();
  assert.equal(fetch.mock.callCount(), 2);
  assert.equal(view.querySelector("h1").textContent, "Payment status moved backwards");
  noRequest(view);
});

test("a final read timeout reports no payment even if the window closes during the read", async t => {
  fakeTimers(t);
  const source = new FakeInvoiceSource();
  source.expiresAt = Date.now() + 5000;
  const { view, options } = await mount("", source);
  const pay = t.mock.method(options.browser, "pay");
  t.mock.method(options.browser, "network", async () => {
    t.mock.method(source, "get", () => new Promise(() => {}));
    return "testnet";
  });
  startWallet(view);
  await setImmediate();
  assertMarked();
  t.mock.timers.tick(10_000);
  await setImmediate();
  assert.equal(pay.mock.callCount(), 0);
  assert.equal(local.size, 0);
  assert.match(view.textContent, /No payment was sent/);
  noRequest(view);
});

for (const first of ["valid", "rejected", "settled"]) {
  test("reload refuses CREATED after " + first + " progress", async t => {
    const body = first === "settled" ? answer("SETTLED") : answer("UNDERPAID");
    if (first === "rejected") body.server_time_ms = -1;
    t.mock.method(globalThis, "fetch", async () => Response.json(body));
    await mount("", new HttpInvoiceSource(shop));
    const { view, encoded } = await mount();
    assert.equal(view.querySelector("h1").textContent, "Payment status moved backwards");
    assert.deepEqual(encoded, []);
    noRequest(view);
    if (first === "settled") assertReceipt((await mount("", new HttpInvoiceSource(shop))).view);
  });
}

test("reload keeps the difference and memo, and isolates progress by shop and nonce", async () => {
  const options = demoOptions(new URLSearchParams());
  const sample = (await options.source.get(sampleNonce))!;
  const open = async (merchantId: string, nonce: string, state: "CREATED" | "UNDERPAID") => {
    const checkout = new ZenvoyCheckout();
    checkout.start({ ...options, merchantId, nonce, source: {
      async get() { return state === "CREATED" ? { ...sample, nonce } : { ...sample, nonce, state, receivedZatoshis: 4_000_000n }; },
    } });
    await setImmediate();
    return checkout as unknown as ElementStub;
  };
  await open("shop", sampleNonce, "UNDERPAID");
  const view = await open("shop", sampleNonce, "UNDERPAID");
  assert.equal(view.querySelector(".amount").textContent, "0.0012 ZEC");
  assert.ok(view.textContent.includes(invoiceMemo(sampleNonce)));
  assert.ok((await open("other", sampleNonce, "CREATED")).querySelector(".qr"));
  assert.ok((await open("shop", "other", "CREATED")).querySelector(".qr"));
  assert.deepEqual([...local.keys()], [progressKey("shop")]);
  assert.match(local.get(progressKey("shop"))!, /^\d+:UNDERPAID:4000000$/);
});

test("progress expires at 24 hours without renewal by unchanged reads", async t => {
  t.mock.timers.enable({ apis: ["Date"], now: Date.now() });
  await mount("state=UNDERPAID");
  t.mock.timers.tick(86_399_999);
  await mount("state=UNDERPAID");
  noRequest((await mount()).view);
  local.set(progressKey("other"), local.get(progressKey())!);
  t.mock.timers.tick(1);
  assert.ok((await mount()).view.querySelector(".qr"));
  assert.equal(local.size, 0);
});

for (const [kind, value] of [
  ["malformed", "broken"], ["unknown", Date.now() + ":OTHER:0"],
  ["bad maximum", Date.now() + ":UNDERPAID:-1"],
  ["oversized maximum", Date.now() + ":UNDERPAID:" + (1n << 64n)],
]) {
  test(kind + " progress cannot authorize a request", async () => {
    local.set(progressKey(), value);
    const { view, encoded } = await mount("state=UNDERPAID");
    assert.equal(view.querySelector("h1").textContent, "Invalid invoice");
    assert.deepEqual(encoded, []);
    noRequest(view);
    assert.equal(local.get(progressKey()), value);
    noRequest((await mount()).view);
  });
}

test("a failed progress write blocks the partial request", async t => {
  t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
  const { view, encoded } = await mount("state=UNDERPAID");
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.deepEqual(encoded, []);
  noRequest(view);
});

test("a failed progress save while hidden keeps the wallet blocked on return", async t => {
  const source = new FakeInvoiceSource();
  const { view, options, encoded } = await mount("", source);
  const connect = t.mock.method(options.browser, "connect");
  const pay = t.mock.method(options.browser, "pay");
  const lock = Promise.withResolvers<void>();
  const request = mock.fn((_name: string, action: () => boolean) => lock.promise.then(action));
  Object.assign(window, { navigator: { locks: { request } } });
  t.after(() => { Reflect.deleteProperty(window, "navigator"); });
  const write = t.mock.method(globals.window.localStorage, "setItem", (key: string, value: string) => {
    if (key === progressKey()) throw Error("quota");
    local.set(key, value);
  });

  source.state = "UNDERPAID";
  startWallet(view);
  await setImmediate();
  assert.equal(request.mock.callCount(), 1);
  assert.equal(write.mock.callCount(), 0);
  setHidden(true);
  lock.resolve();
  await setImmediate();
  assert.equal(write.mock.calls[0].arguments[0], progressKey());
  setHidden(false);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  noRequest(view);
  assert.equal(encoded.length, 1);
  assert.equal(connect.mock.callCount(), 0);
  assert.equal(pay.mock.callCount(), 0);
});

test("an older tab keeps newer progress when both writes are queued", async t => {
  const older = new FakeInvoiceSource();
  const newer = new FakeInvoiceSource();
  const a = await mount("", older);
  const b = await mount("", newer);
  const writes: (() => void)[] = [];
  const locks = { request(_name: string, action: () => boolean) {
    return new Promise<boolean>(resolve => writes.push(() => resolve(action())));
  } };
  Object.assign(window, { navigator: { locks } });
  t.after(() => { Reflect.deleteProperty(window, "navigator"); });

  newer.state = "CONFIRMED";
  older.state = "UNDERPAID";
  b.view.clickButton("Check status");
  a.view.clickButton("Check status");
  await setImmediate();
  assert.equal(writes.length, 2);
  writes[0]();
  const saved = local.get(progressKey())!;
  assert.match(saved, /:CONFIRMED:/);
  writes[1]();
  await setImmediate();
  assert.equal(local.get(progressKey()), saved);
  noRequest(a.view);
});

for (const order of ["earlier first", "later first"]) {
  test("two tabs preserve progress with " + order, async t => {
    Object.assign(window, { navigator });
    t.after(() => { Reflect.deleteProperty(window, "navigator"); });
    const early = new FakeInvoiceSource();
    const late = new FakeInvoiceSource();
    const a = await mount("", early);
    const b = await mount("", late);
    early.state = "UNDERPAID";
    late.state = "CONFIRMED";
    for (const tab of order === "earlier first" ? [a, b] : [b, a]) {
      tab.view.clickButton("Check status");
      await setImmediate();
    }
    assert.match(local.get(progressKey()) ?? "", /:CONFIRMED:/);
    noRequest((await mount("state=UNDERPAID")).view);
    late.state = "SEEN";
    b.view.clickButton("Check status");
    await setImmediate();
    assert.match(local.get(progressKey())!, /:SEEN:/);
    assert.equal(b.view.querySelector("h1").textContent, "Payment found");
  });
}

test("a fall to zero stays withdrawn on reload until the previous high returns", async () => {
  const partial = (await new FakeInvoiceSource("UNDERPAID").get(sampleNonce))!;
  let receivedZatoshis = 2_000_000n;
  const source = { async get() { return { ...partial, state: "UNDERPAID" as const, receivedZatoshis }; } };
  const first = await mount("", source);
  receivedZatoshis = 0n;
  poll();
  await setImmediate();
  const reload = await mount("", source);
  for (const { view } of [first, reload]) {
    assert.match(view.textContent, /Checking your payment.*0\.0000 of 0\.0412 ZEC received/);
    assert.doesNotMatch(view.textContent, /Copy address/);
    noRequest(view);
  }
  assert.deepEqual(reload.encoded, []);
  receivedZatoshis = 2_000_000n;
  poll();
  await setImmediate();
  assert.deepEqual(reload.encoded, first.encoded);
});

test("a fall at the last wallet check never asks the wallet to pay", async t => {
  const { view, options, encoded } = await mount("state=UNDERPAID");
  const partial = (await options.source.get(sampleNonce))!;
  t.mock.method(options.browser, "network", async () => {
    options.source = { async get() { return { ...partial, receivedZatoshis: 1n }; } };
    return "testnet";
  });
  const pay = t.mock.method(options.browser, "pay");
  startWallet(view);
  await setImmediate();
  assert.equal(pay.mock.callCount(), 0);
  assert.equal(view.querySelector("h1").textContent, "Checking your payment");
  assert.equal(encoded.length, 1);
  noRequest(view);
});

for (const [kind, fields] of [
  ["duplicate state", '"state":"SEEN","st\\u0061te":"CREATED"'],
  ["positive received", '"st\\u0061te":"CREATED","rec\\u0065ived":"99999999"'],
]) {
  test("rejected " + kind + " counts only as UNDERPAID", async t => {
    const invalid = JSON.stringify(answer()).replace('"state":"CREATED"', fields);
    let body = invalid;
    t.mock.method(globalThis, "fetch", async () => new Response(body, { headers: { "Content-Type": "application/json" } }));
    const source = new HttpInvoiceSource(shop);
    const first = await mount("", source);
    assert.equal(first.view.querySelector("h1").textContent, "Invalid invoice");
    assert.equal(first.view.querySelector(".amount"), undefined);
    noRequest(first.view);
    body = JSON.stringify(answer());
    const reload = await mount("", source);
    assert.equal(reload.view.querySelector("h1").textContent, "Payment status moved backwards");
    assert.deepEqual(reload.encoded, []);
    body = JSON.stringify(answer("UNDERPAID"));
    assert.match((await mount("", source)).encoded[0], /amount=0\.99999999&/);
  });
}

for (const rejected of ["UNDERPAID", "CREATED"] as const) {
  test("unreachable rejected " + rejected + " withdraws new invoice advice for the page", async t => {
    local.set(marker("shop"), String(Date.now()));
    let body = answer();
    t.mock.method(globalThis, "fetch", async () => Response.json(body));
    const view = hosted();
    await setImmediate();
    for (const [state, advice] of [["EXPIRED", true], [rejected, false], ["EXPIRED", false]] as const) {
      body = { ...answer(state), server_time_ms: -1 };
      view.clickButton("Check status");
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
      assert.equal(view.textContent.includes("new invoice"), advice);
    }
    assert.match(local.get(progressKey("shop"))!, /:EXPIRED:/);
    noRequest(view);
  });
}

test("a higher credit from another tab withdraws an unchanged partial request", async () => {
  const source = new FakeInvoiceSource("UNDERPAID");
  const partial = (await source.get(sampleNonce))!;
  const first = await mount("", source);
  const [notify] = storageListeners;
  await mount("", { async get() { return { ...partial, receivedZatoshis: 4_100_000n }; } });
  notify({ key: progressKey(), newValue: local.get(progressKey()) } as StorageEvent);
  await setImmediate();
  assert.equal(first.view.querySelector("h1").textContent, "Checking your payment");
  noRequest(first.view);
  noRequest((await mount("", source)).view);
});

test("a fall above zero is reported as being checked", async () => {
  const partial = (await new FakeInvoiceSource("UNDERPAID").get(sampleNonce))!;
  let receivedZatoshis = 2_000_000n;
  const { view } = await mount("", { async get() { return { ...partial, receivedZatoshis }; } });
  receivedZatoshis = 1_000_000n;
  poll();
  await setImmediate();
  view.clickButton("Check status");
  await setImmediate();
  assert.match(view.textContent, /The shop is checking your payment\./);
  assert.doesNotMatch(view.textContent, /partial payment/);
});

for (const last of ["SEEN", "SETTLED"]) {
  test("a repeated state ending in " + last + " keeps payment closed", async t => {
    let body = JSON.stringify(answer()).replace('"state":"CREATED"', '"state":"CREATED","state":"' + last + '"');
    t.mock.method(globalThis, "fetch", async () => new Response(body, { headers: { "Content-Type": "application/json" } }));
    const source = new HttpInvoiceSource(shop);
    const first = await mount("", source);
    body = JSON.stringify(answer("UNDERPAID"));
    poll();
    await setImmediate();
    const reload = await mount("", source);
    for (const { view, encoded } of [first, reload]) {
      assert.equal(view.querySelector("h1").textContent, "Payment status moved backwards");
      assert.deepEqual(encoded, []);
      noRequest(view);
    }
  });
}

for (const [initial, reported] of [["OFFLINE", "4000000"], ["UNDERPAID", "4100000"]]) {
  test("an UNDERPAID event with no stored record still lets the shop read save progress after " + initial, async () => {
    const { view, options } = await mount("state=" + initial);
    local.delete(progressKey());
    const [notify] = storageListeners;
    notify({ key: progressKey(), newValue: Date.now() + ":UNDERPAID:" + reported } as StorageEvent);
    assert.equal(local.has(progressKey()), false);
    if (initial === "OFFLINE") options.source = new FakeInvoiceSource("UNDERPAID");
    view.clickButton("Check status");
    await setImmediate();
    assert.match(local.get(progressKey()) ?? "", /^\d+:UNDERPAID:4000000$/);
  });
}

test("a missing progress record after a live event cannot leave the original request open", async () => {
  const { view, encoded } = await mount();
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue: Date.now() + ":UNDERPAID:4000000" } as StorageEvent);
  noRequest(view);
  assert.doesNotMatch(view.textContent, /new invoice/i);
  await setImmediate();
  poll();
  await setImmediate();
  noRequest(view);
  assert.equal(encoded.length, 1);
});

test("a reported payment withdraws other browser advice even when its record is gone", async t => {
  t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
  const { view } = await mount();
  assert.match(view.textContent, /another browser/i);
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue: Date.now() + ":SEEN:0" } as StorageEvent);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.doesNotMatch(view.textContent, /another browser|new invoice/i);
  noRequest(view);
});

test("a reported payment is not forgotten when an older record has replaced it", async () => {
  const { view } = await mount("state=UNDERPAID");
  assert.ok(view.querySelector(".qr"));
  assert.match(local.get(progressKey()) ?? "", /:UNDERPAID:/);
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue: Date.now() + ":SEEN:0" } as StorageEvent);
  await setImmediate();
  // The shop still answers UNDERPAID, which would ask for the difference.
  noRequest(view);
});

test("an invalid stored record blocks payment at once, whatever the event reports", async () => {
  const { view } = await mount("state=UNDERPAID");
  assert.ok(view.querySelector(".qr"));
  local.set(progressKey(), "broken");
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue: Date.now() + ":UNDERPAID:4000000" } as StorageEvent);
  noRequest(view);
});

test("an unreadable record in an event withdraws other browser advice", async t => {
  const { view } = await mount();
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error("storage"); });
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue: "broken" } as StorageEvent);
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.doesNotMatch(view.textContent, /another browser|new invoice/i);
  noRequest(view);
});

test("known progress is saved again when its record has expired", async () => {
  const { view } = await mount("state=UNDERPAID");
  local.set(progressKey(), Date.now() - 86_400_000 + ":UNDERPAID:4000000");
  view.clickButton("Check status");
  await setImmediate();
  const [written] = (local.get(progressKey()) ?? "").split(":");
  assert.ok(Date.now() - Number(written) < 60_000);
});

test("an expired progress event preserves the warning for unreadable corrupt storage", async t => {
  local.set(progressKey(), "broken");
  const store = globals.window.localStorage;
  t.mock.method(store, "setItem", () => { throw Error("quota"); });
  const { view } = await mount();
  assert.doesNotMatch(view.textContent, /another browser|new invoice/i);
  const assertUnchanged = trackUnknown(t, view);
  t.mock.method(store, "getItem", () => { throw Error("storage"); });
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue: Date.now() - 86_400_000 + ":SEEN:0" } as StorageEvent);
  await setImmediate();
  assert.doesNotMatch(view.textContent, /another browser|new invoice/i);
  assertUnchanged();
});

test("a progress event safely blocks payment when storage becomes unreadable", async t => {
  const { view } = await mount();
  assert.ok(view.querySelector(".qr"));
  const [notify] = storageListeners;
  const newValue = Date.now() + ":SEEN:0";
  local.set(progressKey(), newValue);
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error("storage"); });
  assert.doesNotThrow(() => notify({ key: progressKey(), newValue } as StorageEvent));
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  noRequest(view);
  view.clickButton("Check status");
  await setImmediate();
  noRequest(view);
  assert.doesNotMatch(view.textContent, /another browser/i);
});

test("progress from another tab withdraws a first request before the next read", async () => {
  const source = new FakeInvoiceSource();
  const first = await mount("", source);
  const [notify] = storageListeners;
  assert.ok(first.view.querySelector(".qr"));
  await mount("state=UNDERPAID");
  source.state = "UNDERPAID";
  notify({ key: progressKey(), newValue: local.get(progressKey()) } as StorageEvent);
  noRequest(first.view);
  await setImmediate();
  assert.equal(first.view.querySelector(".amount").textContent, "0.0012 ZEC");
});

const json = (body: string) => new Response(body, { headers: { "Content-Type": "application/json" } });

test("a first partial answer with nothing received waits instead of asking for payment", async t => {
  t.mock.method(globalThis, "fetch", async () => Response.json({ ...answer("UNDERPAID"), received: "0" }));
  const { view, encoded } = await mount("", new HttpInvoiceSource(shop));
  assert.equal(view.querySelector("h1").textContent, "Checking your payment");
  assert.deepEqual(encoded, []);
  noRequest(view);
});

for (const state of ["CREATED", "EXPIRED", "UNDERPAID"] as const) {
  test("an answer for another nonce with " + state + " leaves no progress", async t => {
    const other = structuredClone(answer(state));
    other.challenge.extra.memoBinding.nonce = "another-invoice";
    let body: string = JSON.stringify(other);
    if (state === "CREATED") body = body.replace('"state":"CREATED"', '"state":"CREATED","received":"5"');
    t.mock.method(globalThis, "fetch", async () => json(body));
    const source = new HttpInvoiceSource(shop);
    noRequest((await mount("", source)).view);
    assert.equal(local.get(progressKey()), undefined);
    body = JSON.stringify(answer());
    assert.ok((await mount("", source)).view.querySelector(".qr"));
  });
}

const credits = [
  ["a number", '"received":30000000'], ["leading zeros", '"received":"030000000"'], ["a fraction", '"received":"0.3"'],
  ["a repeated name", '"received":"5","rec\\u0065ived":"0"'], ["a reason", '"reason":"late"'], ["a payout", '"payout_tx":"0x1"'],
];
for (const [kind, field] of credits) {
  test("CREATED with " + kind + " closes payment after a reload", async t => {
    let body = JSON.stringify(answer()).replace('"state":"CREATED"', '"state":"CREATED",' + field);
    t.mock.method(globalThis, "fetch", async () => json(body));
    const source = new HttpInvoiceSource(shop);
    noRequest((await mount("", source)).view);
    assert.match(local.get(progressKey()) ?? "", /:UNDERPAID:0$/);
    body = JSON.stringify(answer());
    noRequest((await mount("", source)).view);
  });
}

test("CREATED rejected with zero received keeps no progress", async t => {
  t.mock.method(globalThis, "fetch", async () => json(JSON.stringify(answer()).replace('"state":"CREATED"', '"state":"CREATED","received":"0"')));
  noRequest((await mount("", new HttpInvoiceSource(shop))).view);
  assert.equal(local.get(progressKey()), undefined);
});

for (const [kind, field] of [...credits, ["a repeated state", '"st\\u0061te":"EXPIRED"']]) {
  test("EXPIRED with " + kind + " withdraws new invoice advice", async t => {
    local.set(marker("shop"), String(Date.now()));
    let body = JSON.stringify(answer());
    t.mock.method(globalThis, "fetch", async () => json(body));
    const view = hosted();
    await setImmediate();
    assert.match(view.textContent, /new invoice/);
    body = JSON.stringify(answer("EXPIRED")).replace('"state":"EXPIRED"', '"state":"EXPIRED",' + field);
    view.clickButton("Check status");
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.doesNotMatch(view.textContent, /new invoice/);
  });
}

test("progress saved before the clock moved back still counts and is updated", async t => {
  const start = Date.now();
  t.mock.timers.enable({ apis: ["Date"], now: start });
  await mount("state=UNDERPAID");
  t.mock.timers.setTime(start - 10_000);
  const { view, encoded } = await mount("state=UNDERPAID");
  assert.deepEqual(encoded, []);
  noRequest(view);
  await mount("state=SEEN");
  assert.match(local.get(progressKey())!, /:SEEN:4000000$/);
  t.mock.timers.setTime(start);
  const reload = await mount("state=UNDERPAID");
  assert.deepEqual(reload.encoded, []);
  noRequest(reload.view);
});

test("payment returns once the clock passes a future record", async t => {
  const start = Date.now();
  t.mock.timers.enable({ apis: ["Date"], now: start });
  await mount("state=UNDERPAID");
  t.mock.timers.setTime(start - 10_000);
  const { view } = await mount("state=UNDERPAID");
  noRequest(view);
  t.mock.timers.setTime(start);
  poll();
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
});

test("storage that reads but cannot write blocks the first request", async t => {
  t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
  for (let load = 0; load < 2; load++) {
    const { view, encoded } = await mount();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.deepEqual(encoded, []);
    noRequest(view);
  }
});

for (const state of ["OFFLINE", "CREATED"]) {
  test("a live marker rules out another browser with full storage and " + state, async t => {
    local.set(marker(), String(Date.now()));
    t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
    const { view, encoded } = await mount("state=" + state);
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.deepEqual(encoded, []);
    noRequest(view);
    assert.doesNotMatch(view.textContent, /another browser/i);
  });
}

for (const via of ["storage event", "review", "wallet request"]) {
  test("a marker from a " + via + " rules out another browser on later checks", async t => {
    const { view } = await mount("wallet=unknown");
    if (via !== "wallet request") local.set(marker(), String(Date.now()));
    if (via === "storage event") {
      const [notify] = storageListeners;
      notify({ key: marker(), newValue: local.get(marker()) } as StorageEvent);
    } else {
      startWallet(view);
      await setImmediate();
    }
    assertMarked();
    noRequest(view);
    t.mock.method(globals.window.localStorage, "getItem", () => { throw Error("storage"); });
    view.clickButton("Check status");
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    noRequest(view);
    assert.doesNotMatch(view.textContent, /another browser/i);
  });
}

for (const record of ["marker", "progress"]) {
  test("a refused browser lock does not hide a known " + record, async t => {
    if (record === "marker") local.set(marker(), String(Date.now()));
    else await mount("state=UNDERPAID");
    Object.assign(window, { navigator: { locks: { request: () => Promise.reject(Error("lock")) } } });
    t.after(() => { Reflect.deleteProperty(window, "navigator"); });
    const { view, encoded } = await mount();
    assert.deepEqual(encoded, []);
    noRequest(view);
    assert.doesNotMatch(view.textContent, /another browser/i);
  });
}

test("a failed marker read does not hide known progress", async t => {
  await mount("state=UNDERPAID");
  const store = globals.window.localStorage;
  const get = store.getItem;
  t.mock.method(store, "getItem", (key: string) => {
    if (key === marker()) throw Error("storage");
    return get.call(store, key);
  });
  const { view, encoded } = await mount();
  assert.deepEqual(encoded, []);
  noRequest(view);
  assert.doesNotMatch(view.textContent, /another browser/i);
});

test("a marker written during cleanup blocks payment at once", async t => {
  const other = "zenvoy:pending:" + "a".repeat(64);
  local.set(other, "1");
  const store = globals.window.localStorage;
  const remove = store.removeItem;
  t.mock.method(store, "removeItem", (key: string) => {
    if (key === other) local.set(marker(), String(Date.now()));
    return remove.call(store, key);
  });
  const { view, encoded } = await mount();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.deepEqual(encoded, []);
  noRequest(view);
});

test("a tab that cannot save still learns progress from another tab", async t => {
  t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
  const { view } = await mount();
  const newValue = Date.now() + ":SEEN:1000000";
  local.set(progressKey(), newValue);
  const [notify] = storageListeners;
  notify({ key: progressKey(), newValue } as StorageEvent);
  await setImmediate();
  noRequest(view);
  assert.doesNotMatch(view.textContent, /another browser/i);
});

test("clearing a declined wallet request allows other browser advice if storage later fails", async t => {
  const { view } = await mount("wallet=declined");
  startWallet(view);
  await setImmediate();
  assert.equal(local.has(marker()), false);
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error("storage"); });
  view.clickButton("Back to invoice");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
  assert.match(view.textContent, /another browser/i);
  noRequest(view);
});

test("a marker that could not be cleared still rules out another browser", async t => {
  const { view } = await mount("wallet=declined");
  t.mock.method(globals.window.localStorage, "removeItem", () => { throw Error("storage"); });
  startWallet(view);
  await setImmediate();
  assertMarked();
  t.mock.method(globals.window.localStorage, "getItem", () => { throw Error("storage"); });
  view.clickButton("Back to invoice");
  await setImmediate();
  assert.doesNotMatch(view.textContent, /another browser/i);
});

test("full storage does not hide known progress", async t => {
  await mount("state=UNDERPAID");
  t.mock.method(globals.window.localStorage, "setItem", () => { throw Error("quota"); });
  const { view, encoded } = await mount();
  assert.deepEqual(encoded, []);
  noRequest(view);
  assert.doesNotMatch(view.textContent, /another browser/);
});

test("a successful load remembers stored progress before the shop answers", async () => {
  local.set(progressKey(), Date.now() + ":UNDERPAID:4100000");
  const read = Promise.withResolvers<Invoice | null>();
  const { view, encoded } = await mount("", { get: () => read.promise });
  // Another tab removes the record after load, before the shop reports a lower credit.
  local.delete(progressKey());
  read.resolve(await new FakeInvoiceSource("UNDERPAID").get(sampleNonce));
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Checking your payment");
  assert.deepEqual(encoded, []);
  noRequest(view);
});

test("the storage check leaves nothing behind", async () => {
  await mount();
  assert.equal(local.size, 0);
});

test("progress is read and written inside one browser lock", async t => {
  let held = false;
  let lock = 0;
  const locks = { async request(_name: string, action: () => unknown) {
    held = true;
    lock++;
    try { return action(); } finally { held = false; }
  } };
  Object.assign(window, { navigator: { locks } });
  t.after(() => { Reflect.deleteProperty(window, "navigator"); });
  const store = globals.window.localStorage;
  const seen: string[] = [];
  for (const name of ["getItem", "setItem"] as const) {
    const real = store[name] as (...args: string[]) => unknown;
    t.mock.method(store, name, (...args: string[]) => {
      if (args[0] === progressKey()) { assert.ok(held, name + " outside the lock"); seen.push(name + lock); }
      return real(...args);
    });
  }
  await mount("state=UNDERPAID");
  await setImmediate();
  const write = seen.findIndex(entry => entry.startsWith("setItem"));
  assert.ok(write > 0);
  assert.equal(seen[write - 1], seen[write].replace("setItem", "getItem"));
});

for (const record of ["marker", "progress"]) {
  test("checkout restores this invoice's " + record + " before cleanup", async t => {
    if (record === "marker") local.set(marker(), String(Date.now()));
    else local.set(progressKey(), Date.now() + ":UNDERPAID:4000000");
    const expired = marker("other");
    local.set(expired, "1");
    t.mock.method(globals.window.localStorage, "removeItem", (key: string) => {
      if (key === expired) throw Error("storage");
      return local.delete(key);
    });
    const { view, encoded } = await mount();
    assert.equal(view.querySelector("h1").textContent, "Unknown outcome");
    assert.deepEqual(encoded, []);
    noRequest(view);
    if (record === "progress") assert.match(view.textContent, /Payment status moved backwards/);
    assert.doesNotMatch(view.textContent, /another browser/i);
  });
}

test("expired records leave before the storage check", async t => {
  const old = "zenvoy:progress:" + "0".repeat(64);
  local.set(old, Date.now() - 86_400_001 + ":SEEN:0");
  const store = globals.window.localStorage;
  const real = store.setItem as (...args: string[]) => unknown;
  t.mock.method(store, "setItem", (...args: string[]) => {
    if (local.has(old)) throw Error("quota");
    return real(...args);
  });
  const { view } = await mount();
  assert.equal(local.has(old), false);
  assert.ok(view.querySelector(".qr"));
});
