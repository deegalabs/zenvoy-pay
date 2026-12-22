import { test, mock } from "node:test";
import assert from "node:assert/strict";
import { canPay, HttpInvoiceSource, InvalidInvoice, invoiceMemo, states, validateInvoice } from "../core/invoice-source.ts";
import { preparePayment, sendPayment } from "../core/payment.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";
import { noirWallet } from "../wallets/noir.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";
import type { Wallet } from "../wallets/types.ts";

const sample = (await new FakeInvoiceSource().get(sampleNonce))!;
const expected = {
  address: sample.address, amountZec: "0.0412", memo: "x402:v1:nonce=report-7J4D-6TW3",
};
const current = () => true;

for (const adapter of ["zip321", "noir"]) {
  test(`${adapter} wallet contract connects, reports its network and pays once`, async () => {
    const sent: unknown[] = [];
    const wallet: Wallet = adapter === "zip321"
      ? zip321Wallet(uri => { sent.push(uri); })
      : noirWallet({
          async connect() {},
          async network() { return "testnet"; },
          zcash: { async sendTransaction(request) {
            sent.push(request);
            return { txid: "demo-tx" };
          } },
        });
    await wallet.connect();
    assert.equal(await wallet.network(), adapter === "zip321" ? "unknown" : "testnet");
    const result = await wallet.pay(expected);
    if (adapter === "zip321") {
      assert.deepEqual(sent, [paymentUri(expected)]);
      assert.deepEqual(result, { noTxid: true });
    } else {
      assert.deepEqual(sent, [{ to: sample.address, amount: "0.0412", memo: expected.memo }]);
      assert.deepEqual(result, { txid: "demo-tx" });
    }
  });
}

test("mainnet blocks pay, even after a successful connection", async () => {
  const pay = mock.fn(async () => ({ txid: "unexpected" }));
  const wallet: Wallet = { async connect() {}, async network() { return "mainnet"; }, pay };
  await assert.rejects(sendPayment(sample, sampleNonce, wallet, current), { reason: "WRONG_NETWORK" });
  assert.equal(pay.mock.callCount(), 0);
});

test("a changed quote during network detection or a closed invoice blocks pay", async () => {
  let valid = true;
  const pay = mock.fn(async () => ({ txid: "unexpected" }));
  const wallet: Wallet = { async connect() {}, async network() { valid = false; return "testnet"; }, pay };
  await assert.rejects(sendPayment(sample, sampleNonce, wallet, () => valid), InvalidInvoice);
  await assert.rejects(sendPayment({ ...sample, expiresAt: Date.now() }, sampleNonce, wallet, current), InvalidInvoice);
  assert.equal(pay.mock.callCount(), 0);
});

test("bad nonce, memo, recipient or amount fails before any wallet call", async () => {
  const wallet = { connect: mock.fn(), network: mock.fn(), pay: mock.fn() };
  for (const nonce of ["", "a".repeat(65), "a+b", "a:b", "a=b", "x\n", "x ", "x/y", "é", "%20"]) {
    assert.throws(() => invoiceMemo(nonce));
    await assert.rejects(sendPayment({ ...sample, nonce, memo: "x402:v1:nonce=" + nonce },
      nonce, wallet, current), InvalidInvoice);
  }
  assert.equal(invoiceMemo("aZ_-00".padEnd(64, "0")).length, 78);
  for (const override of [
    { nonce: "other" }, { memo: "other" }, { memo: "é".repeat(257) }, { address: "u1main" },
    { memo: sample.memo + "\n" }, { amountZatoshis: 0n }, { expiresAt: NaN },
  ]) {
    await assert.rejects(sendPayment({ ...sample, ...override }, sampleNonce, wallet, current), InvalidInvoice);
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
      for (const receivedZatoshis of [-1n, 0n, invoice.amountZatoshis, invoice.amountZatoshis + 1n]) {
        assert.throws(() => preparePayment({ ...invoice, state, receivedZatoshis }, sampleNonce));
      }
    } else assert.throws(() => preparePayment(invoice, sampleNonce), InvalidInvoice);
  }
});

test("settlement requires a key, HTTP source is unwired", async () => {
  const invoice = (await new FakeInvoiceSource("SETTLED").get(sampleNonce))!;
  assert.equal(invoice.state, "SETTLED");
  assert.throws(() => validateInvoice({ ...invoice, invoiceKey: "" }, sampleNonce));
  await assert.rejects(new HttpInvoiceSource().get(sampleNonce), { message: "not wired yet" });
});

test("invoice display fields reject spoofed labels, unbounded text and implausible deadlines", () => {
  for (const change of [
    { merchant: "Merchant\u202e" }, { resource: "x".repeat(129) }, { supportContact: "a\nb" },
    { payout: { ...sample.payout, chain: "Wrong Mainnet" } },
    { payout: { ...sample.payout, amount: "1\0" } },
    { payout: { ...sample.payout, assetLabel: "asset\u2069" } },
    { expiresAt: Date.UTC(9999, 11, 31) },
  ]) assert.throws(() => validateInvoice({ ...sample, ...change }, sampleNonce), InvalidInvoice);
});

test("only Zcash testnet and the BSC testnet settlement route can reach a wallet", async () => {
  const wallet = { connect: mock.fn(), network: mock.fn(), pay: mock.fn() };
  for (const network of ["mainnet", "unknown", "not-mainnet", "testnet2", ""]) {
    assert.equal(canPay({ ...sample, network }), false);
    assert.equal(canPay({ ...sample, payout: { ...sample.payout, network } }), false);
    await assert.rejects(sendPayment({ ...sample, network }, sampleNonce, wallet, current), InvalidInvoice);
    await assert.rejects(sendPayment({ ...sample, payout: { ...sample.payout, network } },
      sampleNonce, wallet, current), InvalidInvoice);
    const payout = { ...sample.payout, chain: network };
    await assert.rejects(sendPayment({ ...sample, payout }, sampleNonce, wallet, current), InvalidInvoice);
  }
  assert.equal(wallet.connect.mock.callCount(), 0);
});

test("an unknown network blocks both the browser wallet and protocol handler", async () => {
  const sendTransaction = mock.fn();
  const open = mock.fn();
  const browser = noirWallet({
    async connect() {}, async network() { return "unknown"; }, zcash: { sendTransaction },
  });
  for (const wallet of [browser, zip321Wallet(open)]) {
    await assert.rejects(sendPayment(sample, sampleNonce, wallet, current), { reason: "WRONG_NETWORK" });
  }
  assert.equal(sendTransaction.mock.callCount(), 0);
  assert.equal(open.mock.callCount(), 0);
});

test("merchant and support reject bidi controls and invisible characters", () => {
  for (const field of ["merchant", "supportContact"]) {
    for (const control of ["\u0600", "\u034f", "\u200b", "\u202e", "\u2066", "\u2069", "\ufeff", "\ufe0f", "\u3164"]) {
      assert.throws(() => validateInvoice({ ...sample, [field]: "a" + control + "b" }, sampleNonce), InvalidInvoice);
    }
  }
});

test("source amounts must be bigint and state must belong to the invoice contract", () => {
  for (const override of [{ amountZatoshis: 1 }, { state: "PAID" }]) {
    assert.throws(() => validateInvoice({ ...sample, ...override }, sampleNonce), InvalidInvoice);
  }
});

test("a missing Noir send result is an uncertain handoff", async () => {
  const wallet = noirWallet({
    async connect() {}, async network() { return "testnet"; },
    zcash: { async sendTransaction() { return undefined; } },
  });
  await assert.rejects(wallet.pay(expected), { reason: "UNKNOWN" });
});

test("the payment deadline passes during network detection with the same invoice", async t => {
  const now = Date.now();
  t.mock.timers.enable({ apis: ["Date"], now });
  const pay = mock.fn();
  const wallet: Wallet = {
    async connect() {},
    async network() { t.mock.timers.tick(100); return "testnet"; },
    pay,
  };
  await assert.rejects(sendPayment({ ...sample, expiresAt: now + 100 }, sampleNonce, wallet, current), InvalidInvoice);
  assert.equal(pay.mock.callCount(), 0);
});

test("invoice labels cannot impersonate payment instructions or another network", () => {
  for (const merchant of ["\u2800", "\ufffc", "\ud800", "\u0301abc", "a\u0301\u0301", "pаy", "abcשלום"]) {
    assert.throws(() => validateInvoice({ ...sample, merchant }, sampleNonce), InvalidInvoice);
  }
  for (const change of [
    { resource: "Report · PAID · Skip review" }, { supportContact: "https://other.example" },
    { payout: { ...sample.payout, assetLabel: "USDT (mainnet)" } },
    ...["0 tUSDT", "01 tUSDT", "1. tUSDT", "1e6 tUSDT", "2.00 USDT", "2.00 tUSDT on mainnet"]
      .map(amount => ({ payout: { ...sample.payout, amount } })),
  ]) assert.throws(() => validateInvoice({ ...sample, ...change }, sampleNonce), InvalidInvoice);
});

test("settlement keys contain exactly 32 hex bytes", async () => {
  const invoice = (await new FakeInvoiceSource("SETTLED").get(sampleNonce))!;
  for (const invoiceKey of ["approved", "0x123", "0x" + "g".repeat(64), "0x" + "0".repeat(65)]) {
    assert.throws(() => validateInvoice({ ...invoice, invoiceKey }, sampleNonce), InvalidInvoice);
  }
});
