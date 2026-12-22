import assert from "node:assert/strict";
import { setImmediate } from "node:timers/promises";
import { after, beforeEach, mock, test } from "node:test";
import { states, type InvoiceSource, type Invoice } from "../core/invoice-source.ts";
import { demoOptions } from "../hosted/demo.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";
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
    return this.children.map(node => typeof node === "string" ? node : node.textContent).join("");
  }
  get innerText() { return this.textContent; }
  append(...nodes: ElementStub[]) { this.children.push(...nodes); }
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

let poll: () => void;
const session = new Map<string, string>();
beforeEach(() => session.clear());
const globals = {
  HTMLElement: ElementStub,
  customElements: { define() {} },
  document: {
    activeElement: null as ElementStub | null,
    createElement: (tag: string) => new ElementStub(tag),
    createElementNS: (_namespace: string, tag: string) => new ElementStub(tag),
  },
  window: {
    sessionStorage: {
      getItem: (key: string) => session.get(key) ?? null,
      setItem: (key: string, value: string) => session.set(key, value),
      removeItem: (key: string) => session.delete(key),
    },
    requestAnimationFrame(fn: () => void) { queueMicrotask(fn); },
    setInterval(fn: () => void) { poll = fn; },
    setTimeout() {}, clearTimeout() {}, clearInterval() {},
  },
};
Object.assign(globalThis, globals);
after(() => { for (const key of Object.keys(globals)) Reflect.deleteProperty(globalThis, key); });
const { ZenvoyCheckout } = await import("../ui/checkout.ts");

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

for (const state of ["SETTLED", "EXPIRED"] as const) {
  test(state + " survives stale polls, outages and the other terminal state", async () => {
    const initial = new FakeInvoiceSource();
    const { view, options, encoded } = await mount("", initial);
    initial.state = state;
    poll();
    await setImmediate();
    const title = state === "SETTLED" ? "Merchant paid" : "The invoice closed";
    assert.equal(view.querySelector("h1").textContent, title);
    if (state === "SETTLED") view.clickButton("View receipt");
    for (const source of [
      new FakeInvoiceSource("CREATED"), new FakeInvoiceSource("UNDERPAID"),
      { async get() { throw new Error("offline"); } },
      new FakeInvoiceSource(state === "SETTLED" ? "EXPIRED" : "SETTLED"),
    ]) {
      options.source = source;
      poll();
      await setImmediate();
      assert.equal(view.querySelector("h1").textContent, title);
      assert.equal(view.querySelector(".pay-control"), undefined);
      assert.equal(view.querySelector(".qr"), undefined);
      assert.equal(encoded.length, 1);
      if (state === "SETTLED") assert.equal(view.querySelector("dialog").open, true);
    }
  });
}

test("each state renders and announces its heading, including settlement evidence", async () => {
  const titles = ["Pay for the Market report", "Payment detected", "Zcash confirmed", "Paying merchant",
    "Merchant paid", "The invoice closed", "Amount still due", "Merchant payout failed"];
  for (const [index, state] of states.entries()) {
    const source = new FakeInvoiceSource(state);
    const { view, encoded } = await mount("", source);
    assert.equal(view.querySelector("h1").textContent, titles[index]);
    const live = view.querySelector(".announcements");
    assert.equal(live.attributes.get("aria-live"), "polite");
    assert.equal(live.textContent, titles[index]);
    // Captions and badges are uppercased by the stylesheet.
    for (const selector of [".label", ".tag"]) {
      for (const node of view.querySelectorAll(selector)) {
        assert.ok(!states.some(code => code === node.textContent.toUpperCase()), node.textContent);
      }
    }
    assert.doesNotMatch(view.textContent, /CREATED|SEEN|CONFIRMED|SETTLING|SETTLED|EXPIRED|UNDERPAID|FAILED_PAYOUT|Prepare payout|Check amount|Await .* event|sendTransaction|After cutoff/);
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
      assert.equal(view.querySelector("a").href, invoice.explorerUrl);
      assert.match(view.textContent, /Merchant received on BSC testnet/);
      assert.equal(view.querySelector("a").referrerPolicy, "no-referrer");
      assert.ok(view.textContent.includes(invoice.invoiceKey));
      assert.ok(view.querySelector("a").textContent.includes(new URL(invoice.explorerUrl).host));
      view.clickButton("How to access the report");
      assert.match(view.querySelector("dialog").textContent, /Return to the merchant page.*already recorded/);
      view.clickButton("Close");
      assert.doesNotMatch(view.textContent, /verify-evidence/);
      assert.match(view.textContent, /Evidence is available from the merchant/);
      assert.ok(view.textContent.includes("Your wallet shows the Zcash payment you made. This shows the payout it caused. The published viewing key does not open payments made here."));
    }
  }
});

test("the final status check keeps the review cancellable and explains a changed amount", async () => {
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
    assert.equal(connect.mock.callCount(), 0);
    assert.equal(view.querySelector("dialog"), undefined);
    if (cancel) {
      assert.match(view.querySelector(".announcements").textContent, /Cancelled/);
    } else {
      assert.match(view.querySelector(".announcements").textContent, /invoice changed/);
      assert.match(view.querySelector(".notice").textContent, /Contact the merchant/);
      assert.equal(globals.document.activeElement, view.querySelector("h1"));
    }
  }
});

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
  assert.equal(view.querySelector("h1").textContent, "Payment detected");
});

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
  for (const state of states) {
    checkout.start({
      nonce: sampleNonce, source: new FakeInvoiceSource(state), walletName: "NoirWallet", detected: true,
      browser: noirWallet({
        async connect() {}, async network() { return "testnet"; },
        zcash: { async sendTransaction() { assert.fail("review must not call the wallet"); } },
      }),
      mobile: zip321Wallet(() => assert.fail("review must not open a wallet")),
      uri: paymentUri, encoder: demo.options.encoder,
    });
    await setImmediate();
    assert.doesNotMatch(view.textContent, preview);
    if (state === "CREATED") view.clickButton("Pay with NoirWallet");
    if (state === "UNDERPAID") view.clickButton("Open in wallet");
    if (state === "SETTLED") view.clickButton("View receipt");
    assert.doesNotMatch(view.textContent, preview);
  }
});

for (const state of ["CREATED", "UNDERPAID"]) {
  test(`${state} lets the wallet confirm and rechecks before returning after cancellation`, async () => {
    const { view, options, encoded } = await mount("state=" + state);
    const opened: string[] = [];
    options.mobile = zip321Wallet(uri => { opened.push(uri); }, async () => "testnet");
    view.clickButton("Open in wallet");
    const review = view.querySelector("dialog");
    assert.match(review.textContent, /Nothing is sent until you confirm in your wallet/);
    assert.doesNotMatch(view.textContent, /confirm send|confirm payment|this sends/i);
    for (const group of view.querySelectorAll(".pay-control")) assert.match(group.textContent, /Testnet/);
    assert.deepEqual(opened, []);
    view.clickButton("Continue to wallet");
    await setImmediate();
    assert.equal(opened.length, 1);
    assert.equal(view.querySelector(".pay-control"), undefined);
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
  view.clickButton("Open in wallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  const seen = new FakeInvoiceSource("SEEN");
  seen.expiresAt = (await options.source.get(sampleNonce))!.expiresAt;
  options.source = seen;
  view.clickButton("I did not send. Back to invoice");
  await setImmediate();
  assert.equal(view.querySelector("h1").textContent, "Payment detected");
  assert.equal(view.querySelector(".pay-control"), undefined);
});

test("a missing protocol handler or declined wallet returns directly to available options", async () => {
  for (const scenario of ["no-handler", "declined"]) {
    const { view } = await mount("wallet=" + scenario);
    view.clickButton(scenario === "declined" ? "Pay with NoirWallet" : "Open in wallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    view.clickButton("Back to invoice");
    await setImmediate();
    assert.ok(view.querySelector(".pay-control"));
    assert.ok(view.querySelector(".qr"));
  }
});

test("deadlines show both calendar dates and support comes from the invoice", async () => {
  const { view, options } = await mount();
  const { expiresAt } = (await options.source.get(sampleNonce))!;
  const date = new Date(expiresAt);
  const local = date.toLocaleString("en", { dateStyle: "medium", timeStyle: "medium" });
  const expiry = `${local} local [${date.toISOString().slice(0, 19).replace("T", " ")} UTC]`;
  assert.ok(view.textContent.includes(expiry));
  view.clickButton("Pay with NoirWallet");
  assert.ok(view.querySelector("dialog").textContent.includes(expiry));
  for (const state of ["EXPIRED", "FAILED_PAYOUT"]) {
    const { view, options } = await mount("state=" + state);
    assert.match(view.textContent, /support@example.com/);
    const invoice = (await options.source.get(sampleNonce))!;
    const fallback = await mount("", { async get() { return { ...invoice, supportContact: undefined }; } });
    assert.match(fallback.view.textContent, /\[merchant support contact\]/);
  }
});

test("each QR, keyboard copy action and wallet receives the same complete request", async () => {
  const copied: string[] = [];
  Object.defineProperty(navigator, "clipboard", { configurable: true,
    value: { async writeText(text: string) { copied.push(text); } } });
  try {
    for (const state of ["CREATED", "UNDERPAID"]) {
      session.clear();
      const { view, encoded, options } = await mount("state=" + state);
      const invoice = (await options.source.get(sampleNonce))!;
      const amount = state === "CREATED" ? "0.0412" : "0.0012";
      const uri = `zcash:${invoice.address}?amount=${amount}&memo=${Buffer.from(invoice.memo).toString("base64url")}`;
      const fields = view.querySelectorAll(".copy-value");
      assert.deepEqual(fields.map(el => el.textContent), [invoice.address, invoice.memo, uri]);
      assert.ok(fields.every(el => el.dir === "ltr"));
      for (const kind of ["address", "memo", "payment link"]) view.clickButton("Copy " + kind);
      await setImmediate();
      assert.deepEqual(copied.splice(0), [invoice.address, invoice.memo, uri]);
      assert.deepEqual(encoded, [uri]);
      for (const result of view.querySelectorAll(".copy-result")) {
        assert.equal(result.attributes.get("role"), "status");
        assert.match(result.textContent, /copied/);
      }
      const open = mock.fn();
      options.mobile = zip321Wallet(open, async () => "testnet");
      view.clickButton("Open in wallet");
      view.clickButton("Continue to wallet");
      await setImmediate();
      assert.deepEqual(open.mock.calls[0].arguments, [uri]);
    }
  } finally {
    Reflect.deleteProperty(navigator, "clipboard");
  }
});

test("an unavailable browser wallet leaves the QR and protocol routes enabled", async () => {
  const { view } = await mount("wallet=missing");
  assert.match(view.textContent, /NoirWallet not found/);
  assert.doesNotMatch(view.textContent, /Pay with NoirWallet/);
  assert.ok(view.querySelector(".qr"));
  view.clickButton("Open in wallet");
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
  assert.equal(region.textContent, "Zcash confirmed");

  mounted.view.querySelector("button").focus();
  source.state = "SETTLING";
  mounted.view.clickButton("Check status");
  await setImmediate();
  assert.equal(globals.document.activeElement, mounted.view.querySelector("h1"));
  assert.equal(region.textContent, "");
});

test("a changed invoice closes review and help dialogs with a reason and focus", async () => {
  for (const [state, trigger] of [
    ["CREATED", "Pay with NoirWallet"], ["UNDERPAID", "Open in wallet"],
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
    options.source = { async get() { return { ...original, merchant: "changed.example" }; } };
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
    { resource: "other" }, { payout: { ...original.payout, assetLabel: "Other" } },
    { amountZatoshis: 1n }, { merchant: "other.example" }, { network: "mainnet" },
    { address: "utest1dfkshvmgz9pnclw7u5dqlqlxuucfzdjyemql97h52cn34t4phtxv7ne658hnen39wjzdg7erpnxl2dvamvxe0p9ddacq57ffjwnvtq73c2h78x354szr9spy9tn7qn9f7dqgs79c84x" },
    { payout: { ...original.payout, chain: "other" } },
    { payout: { ...original.payout, network: "mainnet" } },
    { supportContact: "support@other.example" },
    { payout: { ...original.payout, amount: "1 tUSDT" } },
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
  const tx = "0x" + "a".repeat(64);
  const base = "https://testnet.bscscan.com";
  for (const explorerUrl of [
    base + "/address/" + tx, base + "/tx/0x123", base + "/tx/" + tx + "?next=bad",
    base + "/tx/" + tx + "#other", base + "/tx/" + tx + "/", base + "/tx/" + tx.toUpperCase(),
    "https://user@testnet.bscscan.com/tx/" + tx, "https://testnet.bscscan.com:8080/tx/" + tx,
    "https://testnet.bscscan.com.evil.example/tx/" + tx, "http://testnet.bscscan.com/tx/" + tx,
    "https://bscscan.com/tx/123", "https://testnet.bscscan.com.evil.example/",
    "http://testnet.bscscan.com/", "https://testnet.bscscan.com:8080/",
    "https://user@testnet.bscscan.com/", "javascript:alert(1)", "invalid",
  ]) {
    const { view } = await mount("", { async get() { return { ...invoice, explorerUrl }; } });
    assert.equal(view.querySelector("h1").textContent, "Merchant paid");
    assert.equal(view.querySelector("a"), undefined, explorerUrl);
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
  startDemo(preview, new URLSearchParams("state=DECLINED"));
  assert.equal(card.querySelector("h1").textContent, "Wallet declined");
  card.clickButton("Back to invoice");
  await setImmediate();
  assert.ok(card.querySelector(".qr"));
});

for (const state of ["CREATED", "UNDERPAID"] as const) {
  test(state + " closes the review and QR at local expiry without a poll", async t => {
    const now = Date.UTC(2026, 11, 31, 23, 55);
    t.mock.timers.enable({ apis: ["Date", "setTimeout"], now });
    t.mock.method(globals.window, "setTimeout", setTimeout);
    t.mock.method(globals.window, "clearTimeout", clearTimeout);
    const { view } = await mount("state=" + state);
    const local = new Date(now + 600_000).toLocaleString("en", { dateStyle: "medium", timeStyle: "medium" });
    const deadline = local + " local [2027-01-01 00:05:00 UTC]";
    const prefix = state === "CREATED" ? "Expires " : "Use the original memo before ";
    assert.ok(view.textContent.includes(prefix + deadline));
    view.clickButton("Open in wallet");
    const dialog = view.querySelector("dialog");
    assert.equal(dialog.querySelector(".value").textContent, state === "CREATED" ? "0.0412 ZEC" : "0.0012 ZEC");
    assert.ok(dialog.textContent.includes("Invoice expires at " + deadline));
    t.mock.timers.tick(599_999);
    assert.equal(dialog.open, true);
    t.mock.timers.tick(1);
    assert.equal(dialog.open, false);
    assert.equal(view.querySelector("h1").textContent, "The invoice closed");
    assert.ok(view.textContent.includes("Payment window ended " + deadline));
    assert.equal(view.querySelector(".qr"), undefined);
    assert.equal(view.querySelector(".pay-control"), undefined);
  });
}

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
  options.source = { async get() { return { ...partial, resource: "Another report" }; } };
  poll();
  await setImmediate();
  assert.match(view.textContent, /invoice changed/);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("a changed invoice cannot replace wallet uncertainty or invite a retry", async () => {
  for (const wallet of ["unknown", "opened", "pending"]) {
    session.clear();
    const { view, options } = await mount("wallet=unknown");
    const invoice = (await options.source.get(sampleNonce))!;
    if (wallet !== "unknown") options.browser.pay = async () =>
      wallet === "opened" ? { noTxid: true } : { txid: "sent" };
    view.clickButton("Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    options.source = { async get() { return { ...invoice, supportContact: "other@example.com" }; } };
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
  const order = ["CREATED", "UNDERPAID", "SEEN", "CONFIRMED", "SETTLING", "FAILED_PAYOUT"] as const;
  for (const [i, state] of order.entries()) {
    for (const earlier of order.slice(0, i)) {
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
    session.clear();
    const { view, options } = await mount("wallet=unknown");
    if (result === "opened") options.browser.pay = async () => ({ noTxid: true });
    if (result === "pending") options.browser.pay = () => new Promise(() => {});
    view.clickButton("Pay with NoirWallet");
    view.clickButton("Continue to wallet");
    await setImmediate();
    const reload = await mount("state=UNDERPAID");
    assert.match(reload.view.textContent, /Do not send again/);
    assert.deepEqual(reload.encoded, []);
    assert.equal(reload.view.querySelector(".pay-control"), undefined);
    assert.match((await mount("state=SEEN")).view.textContent, /Payment detected/);
  }
});

test("a failed session write blocks wallet dispatch and a decline releases the nonce", async t => {
  const { view, options } = await mount("wallet=declined");
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  assert.ok((await mount()).view.querySelector(".qr"));
  view.clickButton("Back to invoice");
  await setImmediate();
  const pay = t.mock.method(options.browser, "pay");
  t.mock.method(globals.window.sessionStorage, "setItem", () => { throw Error("quota"); });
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
  const oldButton = view.querySelectorAll("button").find(b => b.textContent === "Open in wallet")!;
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
  options.browser.pay = async () => { throw Error(); };
  view.clickButton("Pay with NoirWallet");
  view.clickButton("Continue to wallet");
  await setImmediate();
  back.dispatchEvent(new Event("click"));
  await setImmediate();
  assert.match(view.textContent, /Unknown outcome/);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("partial payment credit cannot shrink after an increase and a polling gap", async () => {
  const sample = (await new FakeInvoiceSource("UNDERPAID").get(sampleNonce))!;
  let receivedZatoshis = 10n;
  const source = { async get() { return { ...sample, state: "UNDERPAID" as const, receivedZatoshis }; } };
  const { view, options } = await mount("", source);
  receivedZatoshis = 20n;
  poll();
  await setImmediate();
  assert.ok(view.querySelector(".qr"));
  options.source = { async get() { return null; } };
  poll();
  await setImmediate();
  options.source = source;
  receivedZatoshis = 19n;
  poll();
  await setImmediate();
  assert.match(view.textContent, /status moved backwards/i);
  assert.equal(view.querySelector(".qr"), undefined);
});

test("a changed deadline stops payment and cannot undo a local cutoff", async t => {
  const now = Date.now();
  t.mock.timers.enable({ apis: ["Date", "setTimeout"], now });
  t.mock.method(globals.window, "setTimeout", setTimeout);
  t.mock.method(globals.window, "clearTimeout", clearTimeout);
  for (const expired of [false, true]) {
    const source = new FakeInvoiceSource();
    const { view } = await mount("", source);
    if (expired) t.mock.timers.tick(600_000);
    source.expiresAt += 600_000;
    poll();
    await setImmediate();
    assert.equal(view.querySelector("h1").textContent, expired ? "The invoice closed" : "This invoice changed");
    assert.equal(view.querySelector(".qr"), undefined);
  }
});

test("every pair of invoice states follows the published checkout transitions", async () => {
  const { readFileSync } = await import("node:fs");
  const spec = readFileSync(new URL("../spec/v1.md", import.meta.url), "utf8");
  for (const state of states) {
    const row = spec.split("\n").find(line => line.startsWith("| " + state + " |"));
    assert.ok(row, state);
    const allowed = row.split("|")[2].trim().split(", ");
    for (const next of states) {
      const source = new FakeInvoiceSource(state);
      const { view } = await mount("", source);
      const initial = view.querySelector("h1").textContent;
      source.state = next;
      poll();
      await setImmediate();
      const pair = state + " → " + next;
      if (state === "SETTLED" || state === "EXPIRED") {
        assert.equal(view.querySelector("h1").textContent, initial, pair);
      } else if (allowed.includes(next)) {
        const expected = await mount("state=" + next);
        assert.equal(view.querySelector("h1").textContent, expected.view.querySelector("h1").textContent, pair);
      } else {
        assert.match(view.textContent, /status moved backwards/i, pair);
      }
      const payable = allowed.includes(next) && ["CREATED", "UNDERPAID"].includes(next);
      assert.equal(!!view.querySelector(".qr"), payable, pair);
      assert.equal(!!view.querySelector(".pay-control"), payable, pair);
    }
  }
});
