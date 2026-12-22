import { test } from "node:test";
import assert from "node:assert/strict";
import { amountZec, encodeMemo, parseAmount, zip321 } from "../core/zip321.ts";

const address = "ztestsapling10yy2ex5dcqkclhc7z7yrnjq2z6feyjad56ptwlfgmy77dmaqqrl9gyhprdx59qgmsnyfska2kez";

// ZIP 321 single-payment amountparam and memoparam examples. The optional
// message is outside the checkout profile. Amount-only examples use empty bytes.
test("ZIP 321 simple memo and money limits", () => {
  assert.equal(zip321(address, 100_000_000n, "This is a simple memo."),
    `zcash:${address}?amount=1&memo=VGhpcyBpcyBhIHNpbXBsZSBtZW1vLg`);
  assert.equal(zip321(address, 2_099_999_999_999_999n, ""),
    `zcash:${address}?amount=20999999.99999999&memo=`);
  assert.equal(zip321(address, 2_100_000_000_000_000n, ""),
    `zcash:${address}?amount=21000000&memo=`);
});

test("ZIP 321 amountparam decimal precision and canonical output", () => {
  for (const [input, zats, output] of [
    ["0.00000001", 1n, "0.00000001"],
    ["0.00000010", 10n, "0.0000001"],
    ["0.04120000", 4_120_000n, "0.0412"],
    ["1.00000000", 100_000_000n, "1"],
    ["1.00000001", 100_000_001n, "1.00000001"],
    ["0001.234", 123_400_000n, "1.234"],
    ["123.456", 12_345_600_000n, "123.456"],
    ["0.789", 78_900_000n, "0.789"],
  ] as const) {
    assert.equal(parseAmount(input), zats);
    assert.equal(amountZec(zats), output);
    assert.equal(amountZec(Number(zats)), output);
  }
});

// ZIP 321 invalid single-payment amounts, including integer overflow examples.
// Duplicate or indexed parameters cannot be expressed by the builder.
test("ZIP 321 rejects invalid amountparam values and fractional zatoshis", () => {
  for (const bad of ["9223372036854775808", "18446744073709551624", "21000000.00000001",
    "-1", "123.", "0", "0.0", "+1", ".1", "1e2", "1.234567891", "1.000000000", " 1", "1\n",
    "1.234&amount=2.345", "1&amount.0=2", "123.45&req-unknown=x", ""]) {
    assert.throws(() => parseAmount(bad));
  }
  for (const bad of [0n, -1n, 0, -1, 0.01, Infinity, NaN, 2_100_000_000_000_001n, 2 ** 53]) {
    assert.throws(() => zip321(address, bad, ""));
  }
  for (const bad of ["", address + "?amount=1", "tmEZhbWHTpdKMw5it8YDspUXSMGQyFwovpU", "u1other"]) {
    assert.throws(() => zip321(bad, 1n, "memo"));
  }
});

test("ZIP 321 memoparam encodes UTF-8 and arbitrary bytes as unpadded base64url", () => {
  // Also exercise the shielded leg of the two-payment example.
  assert.equal(zip321(address, 78_900_000n, "This is a unicode memo ✨🦄🏆🎉"),
    `zcash:${address}?amount=0.789&memo=VGhpcyBpcyBhIHVuaWNvZGUgbWVtbyDinKjwn6aE8J-PhvCfjok`);
  assert.equal(encodeMemo(Uint8Array.of(251, 255)), "-_8");
  assert.equal(encodeMemo("hi"), "aGk");
  assert.equal(encodeMemo("é".repeat(256)), Buffer.from("é".repeat(256)).toString("base64url"));
  assert.throws(() => zip321(address, 1, new Uint8Array(513)));
  assert.throws(() => encodeMemo("é".repeat(257)));
});
