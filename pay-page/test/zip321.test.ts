import { test } from "node:test";
import assert from "node:assert/strict";
import { amountZec, encodeMemo, parseAmount, zip321 } from "../core/zip321.ts";

// ZIP 316 testnet vectors encoded independently with Python hashlib and
// receiver bytes from zcash-test-vectors/unified_address.py.
const address = "utest1s0semzm63sl8yj93kaasfedgah46y82yv0yn475vgjwy02qx934s522yl3zxu8hevvlszypejmd2ldmns7qyl5vn3x3pmv27psfyvl90";

test("the receiver list must contain Orchard, even with a valid testnet prefix and checksum", () => {
  for (const valid of [address,
    "utest1dfkshvmgz9pnclw7u5dqlqlxuucfzdjyemql97h52cn34t4phtxv7ne658hnen39wjzdg7erpnxl2dvamvxe0p9ddacq57ffjwnvtq73c2h78x354szr9spy9tn7qn9f7dqgs79c84x",
    "utest1twtt7pa0ez6zpfppmd3w6wdjnu94uqz4zya5z6rvm55yv3fypvsjhc5ljft76gznagvwq3una4j74j4e87df7k9eg6lj9zd8fjj9m3gzdqvz7q0836kr93gtx8xwef683ylacf385mgunryfa6f4tjsfrz5nwhp3gpv4smztac27vg2q",
    "utest1dmzzdlzuwxr7zn809m3035l4fke7wmec9qwmhssdsdtjr644qmjuf6lldwnf3fp9056j0afc8v6wcyuuhd4ktyjd3mk6qx5rujc2tw2vje6hdy87mct9mjamz60rdnlhp59nkv4v6w6794t3l0crpv83xhcdswjhdqu2y7m7lpa5ty6nu4ku6xymcw2u4wwslqrc6f8jyk5kjgpzd2m",
  ]) assert.equal(zip321(valid, 1n, ""), `zcash:${valid}?amount=0.00000001&memo=`);

  for (const invalid of [
    "ztestsapling10yy2ex5dcqkclhc7z7yrnjq2z6feyjad56ptwlfgmy77dmaqqrl9gyhprdx59qgmsnyfska2kez",
    "utest1eg8xn8elv57zj668gquxekx0hp9j66mczqunfnct6wptr7qc5hgydzzea89sftc9zqw08akv8a85l2jsyfshdgnquyclkadely0zta30", // Sapling only
    "utest18807gf6a4du8ndmhgu5pclhr9x646t7yw4ufwwz7904n87c6q4ve97rywjqlsfgduksuugqqrx9tx3wr55p8rv4wdr78clpc82fpy0830d7f3c66gmutgslu46573x5le6e2v6xufzv8rz38n8yvld2r9my4tlj65r57trecqukffk8m", // Orchard before Sapling
    "utest16agglsr92y7my3srsxtwnprdq4ymm8p658g2z9cxpvwkunt7j0tmku9w9mq7vw3g20laz0gm2hdj909qrdncvjja274u5hjvq5fwv3ma", // Wrong Orchard length
    "utest1tljex4s9tjwcvyjajyk44s5lx902zucj3nx8wph046d85tfa3qetm0xk6f4sha6h6k3elmlfcwjx32ma3c40xfhv5ed6x9qdjr9rqq9rvnc5c7r4f0763k3xv4c5zsru2hdpmy35a63m6luvxclh87nmlvt2mt0y7ry47a6uda6wd3", // Both transparent receiver types
    address.replace("utest1", "xtest1"), address.replace("utest1", "utest2"),
    "utest1q", "utest1bio1", address + "q".repeat(5000), address.slice(0, -1) + "q",
    address.toUpperCase(), address.replace("utest1", "u1"), address.replace("utest1", "utest1i"),
  ]) assert.throws(() => zip321(invalid, 1n, ""), /Orchard/);
});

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
    // ZIP 321, ZEC Transfer Amount. These spellings are equivalent.
    ["50.00", 5_000_000_000n, "50"],
    ["50", 5_000_000_000n, "50"],
    ["050", 5_000_000_000n, "50"],
    ["0.5", 50_000_000n, "0.5"],
    ["00.500", 50_000_000n, "0.5"],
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
    assert.equal(zip321(address, parseAmount(input), ""), `zcash:${address}?amount=${output}&memo=`);
  }
});

// ZIP 321 invalid single-payment amounts, including integer overflow examples.
// Duplicate or indexed parameters cannot be expressed by the builder.
test("ZIP 321 rejects invalid amountparam values and fractional zatoshis", () => {
  for (const bad of ["50,000.00", "50,00", "50.", ".5", "0.123456789", "1%30",
    "9223372036854775808", "18446744073709551624", "21000000.00000001",
    "-1", "123.", "0", "0.0", "+1", ".1", "1e2", "1.234567891", "1.000000000", " 1", "1\n",
    "1.234&amount=2.345", "1&amount.0=2", "123.45&req-unknown=x", ""]) {
    assert.throws(() => parseAmount(bad));
  }
  for (const bad of [0n, -1n, 0, -1, 0.01, Infinity, NaN, 2_100_000_000_000_001n, 2 ** 53]) {
    assert.throws(() => zip321(address, bad, ""));
  }
  // ZIP 321 forbids percent-encoded recipients, authorities and transparent memos.
  for (const bad of ["", address + "?amount=1", "tmEZhbWHTpdKMw5it8YDspUXSMGQyFwovpU", "u1other",
    "//" + address, "%7A" + address.slice(1), address + "?%61mount=1"]) {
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

test("a valid checksum and Orchard receiver cannot substitute for the embedded HRP padding", () => {
  // Same receiver as above, re-jumbled and checksummed with an incorrect
  // embedded prefix or a nonzero final padding byte, respectively.
  for (const invalid of [
    "utest1fyqq5fr7d6e78tag3qfv69ey3tw6rs7d5qpm8ge3uy2vrjgykhc5jyrkmz6d09kawzdagft7wxwe397zx8f4yaqa4mrkj8apl5j5vh83",
    "utest1we2n7ax92x2v77gtcxn48cyfxl8lrj0990x0l5k57hum2m2umu2pf3zux8rwcxldpj04408j5nh4d23wlpu6xg9fvj3d8cd0cy4l8yap",
  ]) assert.throws(() => zip321(invalid, 1n, ""), /Orchard/);
});
