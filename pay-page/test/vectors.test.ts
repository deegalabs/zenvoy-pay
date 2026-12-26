import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import deadline from "../../spec/vectors/deadline.json" with { type: "json" };
import keys from "../../spec/vectors/keys.json" with { type: "json" };
import memo from "../../spec/vectors/memo.json" with { type: "json" };
import table from "../../spec/vectors/states.json" with { type: "json" };
import {
  canPay, InvalidInvoice, invoiceMemo, maxTimeoutSeconds, payoutExplorer, reviewReasons, validateInvoice, type Invoice,
} from "../core/invoice-source.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";

// The same files that the Rust and Solidity tests read. A copy here would hide a change there.
async function invoice(state: Invoice["state"]) {
  return (await new FakeInvoiceSource(state).get(sampleNonce))!;
}

test("the challenge timeout matches the Rust testnet invoice limit", () => {
  const params = readFileSync(new URL("../../crates/core/src/params.rs", import.meta.url), "utf8");
  const testnet = params.match(/pub const TESTNET: ChainParams = ChainParams \{([^;]+)\};/);
  const limit = testnet?.[1].match(/invoice:\s*InvoiceParams\s*\{[^}]*max_timeout_secs:\s*(\d+),/);
  assert.ok(limit, "missing TESTNET.invoice.max_timeout_secs");
  assert.equal(maxTimeoutSeconds, Number(limit[1]));
});

test("the payment window closes as in the shared vectors", async () => {
  const sample = await invoice("CREATED");
  assert.ok(deadline.payment_window.some(row => row.open) && deadline.payment_window.some(row => !row.open));
  for (const { closes_ms, now_ms, open } of deadline.payment_window) {
    assert.equal(canPay({ ...sample, expiresAt: closes_ms, requestedAt: { mono: 0, wall: 0 }, serverTimeMs: 0 },
      { mono: now_ms, wall: now_ms }), open, `${now_ms} of ${closes_ms}`);
  }
});

test("only the payable states of the shared table allow payment", async () => {
  for (const [state, { payable }] of Object.entries(table.states)) {
    assert.equal(canPay(await invoice(state as Invoice["state"]), { mono: 0, wall: 0 }), payable, state);
  }
});

test("memos and nonces follow the shared vectors", async () => {
  const sample = await invoice("CREATED");
  assert.ok(memo.accepted.length && memo.refused_nonces.length && memo.refused_memos.memos.length);
  for (const { nonce, memo: text } of memo.accepted) {
    assert.equal(invoiceMemo(nonce), text);
    validateInvoice({ ...sample, nonce }, nonce);
  }
  for (const nonce of memo.refused_nonces) {
    assert.throws(() => invoiceMemo(nonce), InvalidInvoice, JSON.stringify(nonce));
  }
  const { nonce, memos } = memo.refused_memos;
  for (const text of memos) {
    assert.notEqual(invoiceMemo(nonce), text);
  }
});

test("the invoice keys and the transaction of the shared vectors are accepted as they are", async () => {
  const sample = await invoice("SETTLED");
  assert.ok(sample.state === "SETTLED" && keys.vectors.length);
  for (const { nonce, invoice_key } of keys.vectors) {
    validateInvoice({ ...sample, nonce, invoiceKey: invoice_key }, nonce);
  }
  const { invoice_key, transaction } = keys.on_chain;
  const settled = { ...sample, invoiceKey: invoice_key,
    payoutTx: transaction };
  validateInvoice(settled, sampleNonce);
  assert.equal(payoutExplorer(settled)?.href, "https://testnet.bscscan.com/tx/" + transaction);
});

test("a review needs a known reason and a possible amount", async () => {
  const sample = await invoice("UNDER_REVIEW");
  assert.ok(sample.state === "UNDER_REVIEW");
  assert.deepEqual([...reviewReasons], table.review_reasons);
  for (const reason of reviewReasons) {
    for (const receivedZatoshis of [0n, 1n, sample.amountZatoshis * 2n]) {
      validateInvoice({ ...sample, reason, receivedZatoshis }, sampleNonce);
    }
  }
  for (const change of [
    { reason: "other" }, { reason: undefined }, { reason: "constructor" },
    { receivedZatoshis: -1n }, { receivedZatoshis: 1 }, { receivedZatoshis: undefined },
    { receivedZatoshis: 1n << 64n },
  ]) {
    assert.throws(() => validateInvoice({ ...sample, ...change } as Invoice, sampleNonce), InvalidInvoice,
      Object.keys(change)[0]);
  }
});
