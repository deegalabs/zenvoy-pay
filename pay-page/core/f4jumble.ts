// ZIP 316 F4Jumble inverse for the checkout's bounded, public receiver lists.
// Each half fits in 64 bytes, so G uses only block 0 and each personalized
// BLAKE2b invocation needs one final compression (RFC 7693, sections 2–3).
const iv = [
  0x6a09e667f3bcc908n, 0xbb67ae8584caa73bn, 0x3c6ef372fe94f82bn, 0xa54ff53a5f1d36f1n,
  0x510e527fade682d1n, 0x9b05688c2b3e6c1fn, 0x1f83d9abfb41bd6bn, 0x5be0cd19137e2179n,
];
const sigma = [
  [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15],
  [14, 10, 4, 8, 9, 15, 13, 6, 1, 12, 0, 2, 11, 7, 5, 3],
  [11, 8, 12, 0, 5, 2, 15, 13, 10, 14, 3, 6, 7, 1, 9, 4],
  [7, 9, 3, 1, 13, 12, 11, 14, 2, 6, 5, 10, 4, 0, 15, 8],
  [9, 0, 5, 7, 2, 4, 10, 15, 14, 1, 11, 12, 6, 8, 3, 13],
  [2, 12, 6, 10, 0, 11, 8, 3, 4, 13, 7, 5, 15, 14, 1, 9],
  [12, 5, 1, 15, 14, 13, 4, 10, 0, 7, 6, 3, 9, 2, 8, 11],
  [13, 11, 7, 14, 12, 1, 3, 9, 5, 0, 15, 4, 8, 6, 2, 10],
  [6, 15, 14, 9, 11, 3, 0, 8, 12, 2, 13, 7, 1, 4, 10, 5],
  [10, 2, 8, 4, 7, 6, 1, 5, 15, 11, 9, 14, 3, 12, 13, 0],
];
const mask = (1n << 64n) - 1n;
const rotate = (x: bigint, n: bigint) => ((x >> n) | (x << (64n - n))) & mask;

function round(side: "H" | "G", index: number, input: Uint8Array, target: Uint8Array) {
  const personal = new Uint8Array(16);
  personal.set(new TextEncoder().encode("UA_F4Jumble_" + side));
  personal[13] = index;
  const params = new DataView(personal.buffer);
  const h = iv.slice();
  h[0] ^= 0x01010000n | BigInt(side === "H" ? target.length : 64);
  h[6] ^= params.getBigUint64(0, true);
  h[7] ^= params.getBigUint64(8, true);

  const block = new Uint8Array(128);
  block.set(input);
  const view = new DataView(block.buffer);
  const m = Array.from({ length: 16 }, (_, i) => view.getBigUint64(i * 8, true));
  const v = [...h, ...iv];
  v[12] ^= BigInt(input.length);
  v[14] ^= mask;
  function mix(a: number, b: number, c: number, d: number, x: bigint, y: bigint) {
    v[a] = (v[a] + v[b] + x) & mask;
    v[d] = rotate(v[d] ^ v[a], 32n);
    v[c] = (v[c] + v[d]) & mask;
    v[b] = rotate(v[b] ^ v[c], 24n);
    v[a] = (v[a] + v[b] + y) & mask;
    v[d] = rotate(v[d] ^ v[a], 16n);
    v[c] = (v[c] + v[d]) & mask;
    v[b] = rotate(v[b] ^ v[c], 63n);
  }
  for (let i = 0; i < 12; i++) {
    const s = sigma[i % 10];
    for (let j = 0; j < 4; j++) {
      mix(j, j + 4, j + 8, j + 12, m[s[2 * j]], m[s[2 * j + 1]]);
    }
    for (let j = 0; j < 4; j++) {
      mix(j, 4 + (j + 1) % 4, 8 + (j + 2) % 4, 12 + (j + 3) % 4, m[s[2 * j + 8]], m[s[2 * j + 9]]);
    }
  }
  for (let i = 0; i < 8; i++) view.setBigUint64(i * 8, h[i] ^ v[i] ^ v[i + 8], true);
  for (let i = 0; i < target.length; i++) target[i] ^= block[i];
}

export function unjumble(bytes: Uint8Array) {
  if (bytes.length < 61 || bytes.length > 128) throw new RangeError("Unsupported receiver list");
  const split = Math.floor(bytes.length / 2);
  const left = bytes.subarray(0, split);
  const right = bytes.subarray(split);
  for (const index of [1, 0]) {
    round("H", index, right, left);
    round("G", index, left, right);
  }
}
