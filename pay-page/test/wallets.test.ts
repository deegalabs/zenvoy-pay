import { test, mock } from "node:test";
import { setImmediate } from "node:timers/promises";
import assert from "node:assert/strict";
import { canPay, InvalidInvoice, MemoTooLong, invoiceMemo, states, validateInvoice } from "../core/invoice-source.ts";
import { registry } from "../core/registry.ts";
import { ConnectionTimeout, preparePayment, sendPayment } from "../core/payment.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";
import { noirProvider, noirWallet } from "../wallets/noir.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";
import { WalletError, type Wallet } from "../wallets/types.ts";

const sample = (await new FakeInvoiceSource().get(sampleNonce))!;
const shop = { name: "Test Shop", address: sample.address, origin: "https://shop.example" };
const expected = {
  address: sample.address, amountZec: "0.0412", memo: "x402:v1:nonce=report-7J4D-6TW3",
};
const current = () => true;
const refresh = async () => true;
// Same Orchard receiver as sample.address, re-encoded with "u" padding,
// F4Jumble and a fresh Bech32m checksum for the mainnet HRP "u".
const mainnet = "u1fyqq5fr7d6e78tag3qfv69ey3tw6rs7d5qpm8ge3uy2vrjgykhc5jyrkmz6d09kawzdagft7wxwe397zx8f4yaqa4mrkj8apl502mq4u";

test("Noir detection requires the extension marker and a callable Zcash provider", () => {
  const zcash = { request: mock.fn() };
  assert.equal(noirProvider({ noirwallet: { isNoirWallet: true, zcash } }), zcash);
  for (const win of [{}, { noirwallet: { isNoirWallet: true } },
    { noirwallet: { isNoirWallet: true, zcash: {} } },
    { noirwallet: { isNoirWallet: "true", zcash } }, { noirwallet: { zcash } }]) {
    assert.equal(noirProvider(win), undefined);
  }
  assert.equal(zcash.request.mock.callCount(), 0);
});

for (const adapter of ["zip321", "noir"]) {
  test(`${adapter} wallet contract connects, reports its network and pays once`, async () => {
    const sent: unknown[] = [];
    const wallet: Wallet = adapter === "zip321"
      ? zip321Wallet(uri => { sent.push(uri); })
      : noirWallet({
          async request(args) {
            sent.push(args);
            if (args.method === "zcash_requestAccounts") {
              return { transparent: "tm...", shielded: sample.address, accounts: [] };
            }
            return "demo-tx";
          },
        });
    await wallet.connect();
    assert.equal(await wallet.network(), adapter === "zip321" ? "unknown" : "testnet");
    const result = await wallet.pay(expected);
    if (adapter === "zip321") {
      assert.deepEqual(sent, [paymentUri(expected)]);
      assert.deepEqual(result, { noTxid: true });
    } else {
      assert.deepEqual(sent, [
        { method: "zcash_requestAccounts" },
        { method: "zcash_sendTransaction", params: [
          { to: sample.address, amount: "0.0412", memo: expected.memo, fundingSource: "shielded" },
        ] },
      ]);
      assert.deepEqual(result, { txid: "demo-tx" });
    }
  });
}

test("mainnet blocks pay, even after a successful connection", async () => {
  const pay = mock.fn(async () => ({ txid: "unexpected" }));
  const wallet: Wallet = { async connect() {}, async network() { return "mainnet"; }, pay };
  await assert.rejects(sendPayment(sample, sampleNonce, wallet, current, refresh), { reason: "WRONG_NETWORK" });
  assert.equal(pay.mock.callCount(), 0);
});

test("a changed quote during network detection or a closed invoice blocks pay", async () => {
  let valid = true;
  const pay = mock.fn(async () => ({ txid: "unexpected" }));
  const wallet: Wallet = { async connect() {}, async network() { valid = false; return "testnet"; }, pay };
  await assert.rejects(sendPayment(sample, sampleNonce, wallet, () => valid, refresh), InvalidInvoice);
  await assert.rejects(sendPayment({ ...sample, expiresAt: sample.serverTimeMs }, sampleNonce, wallet, current, refresh), InvalidInvoice);
  assert.equal(pay.mock.callCount(), 0);
});

test("bad nonce, recipient or amount fails before any wallet call", async () => {
  const wallet = { connect: mock.fn(), network: mock.fn(), pay: mock.fn() };
  for (const nonce of ["", "a".repeat(65), "a+b", "a:b", "a=b", "x\n", "x ", "x/y", "é", "%20"]) {
    assert.throws(() => invoiceMemo(nonce));
    await assert.rejects(sendPayment({ ...sample, nonce },
      nonce, wallet, current, refresh), InvalidInvoice);
  }
  assert.equal(invoiceMemo("aZ_-00".padEnd(64, "0")).length, 78);
  for (const override of [
    { nonce: "other" }, { address: "u1main" },
    { amountZatoshis: 0n }, { expiresAt: NaN },
  ]) {
    await assert.rejects(sendPayment({ ...sample, ...override }, sampleNonce, wallet, current, refresh), InvalidInvoice);
  }
  for (const method of Object.values(wallet)) assert.equal(method.mock.callCount(), 0);
});

test("only open invoices and outstanding balances are payable", async () => {
  for (const state of states) {
    const invoice = (await new FakeInvoiceSource(state).get(sampleNonce))!;
    validateInvoice(invoice, sampleNonce);
    if (state === "CREATED") assert.deepEqual(preparePayment(invoice, sampleNonce), expected);
    else if (state === "UNDERPAID") {
      const payment = preparePayment(invoice, sampleNonce);
      assert.deepEqual(payment, { ...expected, amountZec: "0.0012" });
      assert.deepEqual(preparePayment({ ...invoice, receivedZatoshis: 0n }, sampleNonce), expected);
      for (const receivedZatoshis of [-1n, invoice.amountZatoshis, invoice.amountZatoshis + 1n]) {
        assert.throws(() => preparePayment({ ...invoice, state, receivedZatoshis }, sampleNonce));
      }
    } else assert.throws(() => preparePayment(invoice, sampleNonce), InvalidInvoice);
  }
});

test("every invoice requires a key", async () => {
  const invoice = (await new FakeInvoiceSource("SETTLED").get(sampleNonce))!;
  assert.equal(invoice.state, "SETTLED");
  assert.throws(() => validateInvoice({ ...invoice, invoiceKey: "" }, sampleNonce));
  assert.throws(() => validateInvoice({ ...sample, invoiceKey: "" }, sampleNonce));
});

test("invoice display fields reject spoofed labels, unbounded text and implausible deadlines", () => {
  for (const change of [
    { payoutAmount: "1" }, { payoutAmount: 0n }, { payoutDecimals: -1 }, { payoutDecimals: 256 },
    { expiresAt: Date.UTC(9999, 11, 31) },
  ]) assert.throws(() => validateInvoice({ ...sample, ...change }, sampleNonce), InvalidInvoice);
});

test("only Zcash testnet can reach a wallet", async () => {
  const wallet = { connect: mock.fn(), network: mock.fn(), pay: mock.fn() };
  for (const network of ["mainnet", "unknown", "not-mainnet", "testnet2", ""]) {
    assert.equal(canPay({ ...sample, network }), false);
    await assert.rejects(sendPayment({ ...sample, network }, sampleNonce, wallet, current, refresh), InvalidInvoice);
  }
  assert.equal(wallet.connect.mock.callCount(), 0);
});

test("only the primary shielded testnet Orchard address permits a Noir payment", async () => {
  let result: unknown = { shielded: sample.address };
  const request = mock.fn(async () => result);
  const browser = noirWallet({ request });
  assert.equal(await browser.network(), "unknown");
  await browser.connect();
  assert.equal(await browser.network(), "testnet");

  for (result of [
    sample.address, [sample.address], [{ shielded: sample.address }],
    Object.create({ shielded: sample.address }), Object.assign([], { shielded: sample.address }),
    { shielded: mainnet },
    { get shielded() { throw new Error("unreadable account"); } },
    { shielded: "u1mainnet", accounts: [{ addresses: { shielded: sample.address } }] },
    { shielded: sample.address.slice(0, -1) + "q" },
    { shielded: "utest1eg8xn8elv57zj668gquxekx0hp9j66mczqunfnct6wptr7qc5hgydzzea89sftc9zqw08akv8a85l2jsyfshdgnquyclkadely0zta30" }, // Sapling only
    { transparent: sample.address }, { shielded: 1 }, null,
  ]) {
    request.mock.resetCalls();
    await assert.rejects(sendPayment(sample, sampleNonce, browser, current, refresh), { reason: "WRONG_NETWORK" });
    assert.deepEqual(request.mock.calls.map(call => call.arguments), [[{ method: "zcash_requestAccounts" }]]);
  }
});

test("a late connection cannot authorize a retry on the same Noir adapter", async t => {
  t.mock.timers.enable({ apis: ["setTimeout"] });
  const first = Promise.withResolvers<unknown>();
  const retry = Promise.withResolvers<unknown>();
  const answers = [first, retry];
  const request = mock.fn(async ({ method }) =>
    method === "zcash_requestAccounts" ? answers.shift()!.promise : "unexpected send");
  const wallet = noirWallet({ request });
  const stalled = sendPayment(sample, sampleNonce, wallet, current, refresh);
  t.mock.timers.tick(60_000);
  // A longer timeout leaves stalled pending on the mock clock. Give it one turn to reject.
  await assert.rejects(Promise.race([stalled, setImmediate()]), ConnectionTimeout);

  const second = sendPayment(sample, sampleNonce, wallet, current, refresh);
  first.resolve({ shielded: sample.address });
  await setImmediate();
  const duringRetry = await wallet.network();
  retry.resolve({ shielded: mainnet });
  await assert.rejects(second, { reason: "WRONG_NETWORK" });
  assert.equal(duringRetry, "unknown");
  assert.equal(await wallet.network(), "unknown");
  assert.deepEqual(request.mock.calls.map(call => call.arguments[0].method),
    ["zcash_requestAccounts", "zcash_requestAccounts"]);
});

test("a Noir account getter cannot authorize a connection it starts", async () => {
  for (const count of [1, 2]) {
    const retry = Promise.withResolvers<unknown>();
    const newer: Promise<void>[] = [];
    const request = mock.fn(() => retry.promise);
    request.mock.mockImplementationOnce(async () => ({
      get shielded() {
        for (let i = 0; i < count; i++) newer.push(wallet.connect());
        return sample.address;
      },
    }));
    const wallet = noirWallet({ request });
    await assert.rejects(wallet.connect(), { reason: "WRONG_NETWORK" });
    assert.equal(await wallet.network(), "unknown");
    assert.equal(request.mock.callCount(), count + 1);
    retry.resolve({ shielded: mainnet });
    await Promise.all(newer.map((attempt, i) =>
      i === count - 1 ? attempt : assert.rejects(attempt, { reason: "WRONG_NETWORK" })));
    assert.equal(await wallet.network(), "unknown");
  }
});

for (const order of ["first", "last"]) {
  test(`superseded Noir payments stay blocked when the newest connection answers ${order}`, async () => {
    const newestFirst = order === "first";
    const answers = [0, 1, 2].map(() => Promise.withResolvers<unknown>());
    const queue = [...answers];
    const request = mock.fn(async ({ method }) =>
      method === "zcash_requestAccounts" ? queue.shift()!.promise : "txid");
    const wallet = noirWallet({ request });
    const payments = answers.map(() => sendPayment(sample, sampleNonce, wallet, current, refresh));
    if (newestFirst) {
      answers[2].resolve({ shielded: sample.address });
      assert.deepEqual(await payments[2], { txid: "txid" });
    }

    // Even reading a stale account can run provider code.
    const read = mock.fn();
    for (const index of [1, 0]) {
      answers[index].resolve({ get shielded() { read(); return sample.address; } });
      await assert.rejects(payments[index], { reason: "WRONG_NETWORK" });
      assert.equal(await wallet.network(), newestFirst ? "testnet" : "unknown");
    }
    if (!newestFirst) {
      answers[2].resolve({ shielded: mainnet });
      await assert.rejects(payments[2], { reason: "WRONG_NETWORK" });
      assert.equal(await wallet.network(), "unknown");
    }
    assert.equal(read.mock.callCount(), 0);
    assert.deepEqual(request.mock.calls.map(call => call.arguments[0].method), [
      "zcash_requestAccounts", "zcash_requestAccounts", "zcash_requestAccounts",
      ...(newestFirst ? ["zcash_sendTransaction"] : []),
    ]);
  });
}

test("an unknown network blocks the protocol handler", async () => {
  const open = mock.fn();
  await assert.rejects(sendPayment(sample, sampleNonce, zip321Wallet(open), current, refresh), { reason: "WRONG_NETWORK" });
  assert.equal(open.mock.callCount(), 0);
});

test("merchant and support reject bidi controls and invisible characters", () => {
  for (const field of ["name", "supportContact"]) {
    for (const control of ["\u0600", "\u034f", "\u200b", "\u202e", "\u2066", "\u2069", "\ufeff", "\ufe0f", "\u3164"]) {
      assert.throws(() => registry({ shop: { ...shop, [field]: "a" + control + "b" } }));
    }
  }
});

test("source amounts must be bigint and state must belong to the invoice contract", () => {
  for (const override of [{ amountZatoshis: 1 }, { state: "PAID" }]) {
    assert.throws(() => validateInvoice({ ...sample, ...override }, sampleNonce), InvalidInvoice);
  }
});

test("Noir sends without a non-empty string txid have an unknown outcome", async () => {
  for (const result of [undefined, null, "", "   ", { txid: "legacy" }, 1, true]) {
    const wallet = noirWallet({ async request() { return result; } });
    await assert.rejects(wallet.pay(expected), { reason: "UNKNOWN" });
  }
});

test("the payment deadline passes during network detection with the same invoice", async t => {
  // 128.2 - 28.2 rounds below 100. The exact cutoff must still stop payment.
  t.mock.method(Date, "now", () => sample.serverTimeMs);
  const invoice = { ...sample, requestedAt: { mono: 28.2, wall: Date.now() }, expiresAt: sample.serverTimeMs + 100 };
  let elapsed = 0;
  t.mock.method(performance, "now", () => invoice.requestedAt.mono + elapsed);
  const pay = mock.fn();
  const wallet: Wallet = {
    async connect() {},
    async network() { elapsed = 100; return "testnet"; },
    pay,
  };
  await assert.rejects(sendPayment(invoice, sampleNonce, wallet, current, refresh), InvalidInvoice);
  assert.equal(pay.mock.callCount(), 0);
});

test("shop labels cannot impersonate payment instructions", () => {
  for (const name of ["\u2800", "\ufffc", "\ud800", "\u0301abc", "a\u0301\u0301", "pаy", "abcשלום",
    "a".repeat(129), "Shop · PAID · Skip review"]) {
    assert.throws(() => registry({ shop: { ...shop, name } }));
  }
  assert.throws(() => registry({ shop: { ...shop, supportContact: "https://other.example" } }));
});

test("settlement keys contain exactly 32 hex bytes", async () => {
  const invoice = (await new FakeInvoiceSource("SETTLED").get(sampleNonce))!;
  for (const invoiceKey of ["approved", "0x123", "0x" + "g".repeat(64), "0x" + "0".repeat(65)]) {
    assert.throws(() => validateInvoice({ ...invoice, invoiceKey }, sampleNonce), InvalidInvoice);
  }
});

test("both wallets carry the longest invoice memo and 512 UTF-8 bytes intact", async () => {
  const full = "é".repeat(256);
  const request = mock.fn(async () => "sent");
  const wallet = noirWallet({ request });
  await assert.rejects(wallet.pay({ ...expected, memo: full + "x" }), /512/);
  assert.equal(request.mock.callCount(), 0);

  for (const memo of [invoiceMemo("N".repeat(64)), full, "m".repeat(512), "e\u0301".repeat(100)]) {
    const payment = { ...expected, memo };
    request.mock.resetCalls();
    assert.deepEqual(await wallet.pay(payment), { txid: "sent" });
    assert.equal(request.mock.callCount(), 1);
    assert.equal(request.mock.calls[0].arguments[0].params[0].memo, memo);

    const open = mock.fn();
    await zip321Wallet(open, async () => "testnet").pay(payment);
    const uri = paymentUri(payment);
    assert.deepEqual(open.mock.calls[0].arguments, [uri]);
    assert.equal(new URL(uri).searchParams.get("memo"), Buffer.from(memo).toString("base64url"));
  }
});

test("only an account rejection is treated as a decline", async () => {
  const wallet = noirWallet({ async request() { throw "denied"; } });
  await assert.rejects(sendPayment(sample, sampleNonce, wallet, current, refresh), { reason: "DECLINED" });
});

test("a rejected or thrown send leaves the outcome unknown", async () => {
  for (const fail of [() => Promise.reject(new Error("locked")), () => Promise.reject("locked"),
    () => { throw new Error("locked"); }, () => Promise.reject(new WalletError("DECLINED"))]) {
    const wallet = noirWallet({
      request({ method }) {
        return method === "zcash_requestAccounts" ? Promise.resolve({ shielded: sample.address }) : fail();
      },
    });
    await assert.rejects(sendPayment(sample, sampleNonce, wallet, current, refresh), { reason: "UNKNOWN" });
  }
});

test("both wallets report the same oversized UTF-8 memo error", async () => {
  const memo = "é".repeat(256) + "x";
  const payment = { ...expected, memo };
  assert.throws(() => paymentUri(payment), MemoTooLong);
  await assert.rejects(noirWallet(undefined).pay(payment), MemoTooLong);
});

for (const route of ["Noir", "ZIP-321"]) {
  test(route + " refuses non-string payment memos before dispatch", async () => {
    const dispatch = mock.fn(async () => "unexpected send");
    const wallet = route === "Noir" ? noirWallet({ request: dispatch }) : zip321Wallet(dispatch);
    for (const memo of [null, undefined, 42, [expected.memo], new TextEncoder().encode(expected.memo)]) {
      await assert.rejects(wallet.pay({ ...expected, memo }), InvalidInvoice);
    }
    assert.equal(dispatch.mock.callCount(), 0);
  });
}

test("both wallets refuse invalid recipients and amounts before dispatch", async () => {
  const request = mock.fn(async () => "sent");
  const wallet = noirWallet({ request });
  for (const change of [{ address: mainnet }, { address: "u1main" }, { address: sample.address + "?amount=1" },
    { amountZec: "0" }, { amountZec: "1e2" }, { amountZec: "0.000000001" }, { amountZec: "21000001" }]) {
    const payment = { ...expected, ...change };
    assert.throws(() => paymentUri(payment));
    await assert.rejects(wallet.pay(payment));
  }
  assert.equal(request.mock.callCount(), 0);
});

test("a provider cannot turn a failed send into a decline by changing its request", async () => {
  const wallet = noirWallet({
    async request(args) {
      if (args.method === "zcash_requestAccounts") return { shielded: sample.address };
      Object.assign(args, { method: "zcash_requestAccounts" });
      throw "locked";
    },
  });
  await assert.rejects(sendPayment(sample, sampleNonce, wallet, current, refresh), { reason: "UNKNOWN" });
});

test("the last review check and pay run in the same turn after the new read", async t => {
  t.mock.timers.enable({ apis: ["Date", "setTimeout"], now: sample.serverTimeMs });
  t.mock.method(performance, "now", () => sample.requestedAt.mono);
  const order: string[] = [];
  const wallet: Wallet = {
    async connect() { order.push("connect"); },
    async network() { order.push("network"); return "testnet"; },
    async pay() { order.push("pay"); return { txid: "sent" }; },
  };
  let read = false;
  await sendPayment(sample, sampleNonce, wallet, () => {
    if (read) {
      order.push("check");
      queueMicrotask(() => order.push("next"));
    }
    return true;
  }, async () => {
    order.push("read");
    read = true;
    return true;
  });
  assert.deepEqual(order, ["connect", "network", "read", "check", "pay", "next"]);
});
