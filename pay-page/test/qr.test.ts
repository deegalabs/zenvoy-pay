import assert from "node:assert/strict";
import { test } from "node:test";
import { preparePayment } from "../core/payment.ts";
import { FakeInvoiceSource, sampleNonce } from "../hosted/fake-source.ts";
import jsQR from "jsqr";
import qrcode from "qrcode-generator";
import { qrPath } from "../ui/qr.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";

for (const state of ["CREATED", "UNDERPAID"] as const) {
  test(state + " production SVG decodes to the exact address, amount and memo", async () => {
    const invoice = (await new FakeInvoiceSource(state).get(sampleNonce))!;
    const uri = paymentUri(preparePayment(invoice, sampleNonce));
    const { path, size } = await qrPath(uri);
    const scale = 5;
    const width = size * scale;
    const pixels = new Uint8ClampedArray(width * width * 4).fill(255);
    for (const [, x, y] of path.matchAll(/M(\d+) (\d+)h1v1h-1z/g)) {
      for (let dy = 0; dy < scale; dy++) {
        const start = ((Number(y) * scale + dy) * width + Number(x) * scale) * 4;
        for (let i = start; i < start + scale * 4; i += 4) pixels.fill(0, i, i + 3);
      }
    }
    const decoded = jsQR(pixels, width, width);
    assert.ok(decoded);
    const address = "utest1s0semzm63sl8yj93kaasfedgah46y82yv0yn475vgjwy02qx934s522yl3zxu8hevvlszypejmd2ldmns7qyl5vn3x3pmv27psfyvl90";
    const amount = state === "CREATED" ? "0.0412" : "0.0012";
    const memo = Buffer.from("x402:v1:nonce=report-7J4D-6TW3").toString("base64url");
    assert.equal(decoded.data, `zcash:${address}?amount=${amount}&memo=${memo}`);

    // jsQR repairs mirrored codes. Check the rendered module orientation separately.
    const matrix = qrcode(0, "M");
    matrix.addData(decoded.data, "Byte");
    matrix.make();
    assert.equal(size, matrix.getModuleCount() + 8);
    for (let row = 0; row < size - 8; row++) {
      for (let col = 0; col < size - 8; col++) {
        const pixel = ((row + 4) * width + col + 4) * scale * 4;
        assert.equal(pixels[pixel] === 0, matrix.isDark(row, col), `row ${row}, column ${col}`);
      }
    }
  });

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
    assert.equal(href, `zcash:${invoice.address}?amount=${amount}&memo=${Buffer.from(payment.memo).toString("base64url")}`);
  });
}
