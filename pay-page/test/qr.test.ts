import assert from "node:assert/strict";
import { test } from "node:test";
import { preparePayment } from "../core/payment.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";
import { encodeQr, qrPath } from "../ui/qr.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";

test("qrcode-generator encodes a known ZIP-321 request with the production adapter", async t => {
  try {
    import.meta.resolve("qrcode-generator");
  } catch (error) {
    if (!(error instanceof Error && "code" in error && error.code === "ERR_MODULE_NOT_FOUND")) throw error;
    const message = "qrcode-generator 2.0.4 is required for QR integration. Install dependencies and run npm run test:qr.";
    if (process.argv.includes("--require-encoder")) assert.fail(message);
    return t.skip(message);
  }

  const uri = "zcash:utest1s0semzm63sl8yj93kaasfedgah46y82yv0yn475vgjwy02qx934s522yl3zxu8hevvlszypejmd2ldmns7qyl5vn3x3pmv27psfyvl90" +
    "?amount=0.0412&memo=eDQwMjp2MTpub25jZT1yZXBvcnQtN0o0RC02VFcz";
  const matrix = await encodeQr(uri);
  // 176 bytes at error correction M require version 9 (53 modules).
  assert.equal(matrix.getModuleCount(), 53);
  assert.equal(matrix.isDark(0, 0), true);
  assert.equal(matrix.isDark(1, 1), false);
  const qr = await qrPath(uri);
  assert.equal(qr.size, 61);
  assert.ok(qr.path.startsWith("M4 4h1v1h-1z"));
});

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
