import assert from "node:assert/strict";
import { test } from "node:test";
import { preparePayment } from "../core/payment.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";
import { qrPath } from "../ui/qr.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";

for (const state of ["CREATED", "UNDERPAID"] as const) {
  test(`${state} QR, link and adapter use the same ZIP-321 URI`, async () => {
    const invoice = (await new FakeInvoiceSource(state).get(sampleNonce))!;
    const payment = preparePayment(invoice, sampleNonce);
    const href = new URL(paymentUri(payment)).href;
    const recorded: string[] = [];
    const qr = await qrPath(href, uri => {
      recorded.push(uri);
      return { getModuleCount: () => 2, isDark: (r, c) => r === c };
    });
    assert.deepEqual(qr, { path: "M4 4h1v1h-1zM5 5h1v1h-1z", size: 10 });
    await zip321Wallet(uri => { recorded.push(uri); }).pay(payment);
    assert.deepEqual(recorded, [href, href]);
    const amount = state === "CREATED" ? "0.0412" : "0.0012";
    assert.equal(href, `zcash:${invoice.address}?amount=${amount}&memo=${Buffer.from(invoice.memo).toString("base64url")}`);
  });
}
