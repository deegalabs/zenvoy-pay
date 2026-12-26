import assert from "node:assert/strict";
import { test } from "node:test";
import { states, validateInvoice } from "../core/invoice-source.ts";
import { sendPayment } from "../core/payment.ts";
import { demoOptions } from "../hosted/demo.ts";

const demo = (query: string) => demoOptions(new URLSearchParams(query));

test("the demo loads every state by nonce", async () => {
  for (const state of states) {
    const { source, nonce } = demo("state=" + state);
    const invoice = await source.get(nonce);
    assert.ok(invoice);
    validateInvoice(invoice, nonce);
    assert.equal(invoice.state, state);
    assert.equal(await source.get("another"), null);
  }
  for (const state of ["EMPTY", "bogus"]) {
    const { source, nonce } = demo("state=" + state);
    assert.equal(await source.get(nonce), null);
  }
});

for (const route of ["mobile", "browser"] as const) {
  test(`${route} simulation advances only through subsequent invoice reads`, async t => {
    t.mock.timers.enable({ apis: ["Date"], now: 1_800_000_000_000 });
    const options = demo("state=UNDERPAID");
    const { source, nonce } = options;
    const read = async () => (await source.get(nonce))!;
    const invoice = await read();
    await sendPayment(invoice, nonce, options[route], () => true, async () => !!await source.get(nonce));
    assert.equal(invoice.state, "UNDERPAID");
    for (const state of ["SEEN", "CONFIRMED", "SETTLING", "SETTLED"]) {
      assert.equal((await read()).state, state);
      t.mock.timers.tick(4000);
    }
  });
}

test("demo errors keep the original invoice and never simulate a payment", async () => {
  for (const [scenario, reason] of [
    ["missing", "MISSING_WALLET"], ["mainnet", "WRONG_NETWORK"], ["declined", "DECLINED"],
    ["unknown", "UNKNOWN"], ["no-handler", "NO_HANDLER"],
  ]) {
    const { source, nonce, mobile, browser } = demo("wallet=" + scenario);
    const invoice = (await source.get(nonce))!;
    const wallet = scenario === "no-handler" ? mobile : browser;
    await assert.rejects(sendPayment(invoice, nonce, wallet, () => true, async () => !!await source.get(nonce)), { reason });
    assert.equal((await source.get(nonce))?.state, "CREATED");
  }
});

test("only named scenarios control the demo invoice and wallet", async t => {
  t.mock.timers.enable({ apis: ["Date"], now: 1_800_000_000_000 });
  t.mock.method(performance, "now", () => 0);
  const input = demo("state=SETTLED&nonce=external&address=other&payee=bad&merchant=bad&amount=1&payout_tx=https://invalid&network=mainnet");
  const expected = demo("state=SETTLED");
  assert.equal(input.nonce, expected.nonce);
  const invoice = await input.source.get(input.nonce);
  assert.deepEqual(invoice, await expected.source.get(expected.nonce));
  for (const query of ["state=constructor", "wallet=not-mainnet", "state=CREATED%20"]) {
    const { source, nonce } = demo(query);
    assert.equal(await source.get(nonce), null);
  }
});

test("the simulated decline happens during connection before a send", async () => {
  const { browser } = demo("wallet=declined");
  await assert.rejects(browser.connect(), { reason: "DECLINED" });
});

test("the mainnet demo also refuses the phone handoff", async () => {
  const { source, nonce, mobile } = demo("wallet=mainnet");
  const invoice = (await source.get(nonce))!;
  await assert.rejects(sendPayment(invoice, nonce, mobile, () => true, async () => !!await source.get(nonce)), { reason: "WRONG_NETWORK" });
  assert.equal((await source.get(nonce))?.state, "CREATED");
});
