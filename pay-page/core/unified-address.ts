import { unjumble } from "./f4jumble.ts";

const hrp = "utest";
const alphabet = "qpzry9x8gf2tvdw0s3jn54khce6mua7l";
const generators = [0x3b6a57b2, 0x26508e6d, 0x1ea119fa, 0x3d4233dd, 0x2a1462b3];
const padding = new Uint8Array(16);
padding.set(new TextEncoder().encode(hrp));

// Bech32m with the ZIP 316 length limit for known revision 0 receivers.
// Orchard plus optional Sapling and one transparent receiver takes 61–128 bytes.
function decode(address: string): Uint8Array | null {
  if (typeof address !== "string" || address.length < 110 || address.length > 217 ||
      !address.startsWith(hrp + "1")) return null;
  const words = Array.from(address.slice(hrp.length + 1), char => alphabet.indexOf(char));
  if (words.includes(-1)) return null;
  const codes = [...hrp].map(char => char.charCodeAt(0));
  let check = 1;
  for (const word of [...codes.map(c => c >> 5), 0, ...codes.map(c => c & 31), ...words]) {
    const high = check >>> 25;
    check = ((check & 0x1ffffff) << 5) ^ word;
    for (let i = 0; i < 5; i++) if (high & (1 << i)) check ^= generators[i];
  }
  if (check !== 0x2bc830a3) return null;

  const bytes = [];
  let buffer = 0, bits = 0;
  for (const word of words.slice(0, -6)) {
    buffer = (buffer << 5) | word;
    bits += 5;
    if (bits >= 8) {
      bits -= 8;
      bytes.push((buffer >> bits) & 255);
    }
  }
  if (bits >= 5 || (buffer & ((1 << bits) - 1)) !== 0) return null;
  return Uint8Array.from(bytes);
}

export function hasTestnetOrchard(address: string): boolean {
  const bytes = decode(address);
  if (!bytes) return false;
  unjumble(bytes);
  const end = bytes.length - padding.length;
  if (!padding.every((value, i) => bytes[end + i] === value)) return false;

  // All supported typecodes and lengths have one-byte CompactSize encodings.
  // ZIP 316 requires ascending, distinct types and excludes P2PKH + P2SH.
  const lengths = [20, 20, 43, 43];
  let previous = -1;
  for (let offset = 0; offset < end;) {
    const type = bytes[offset++];
    const size = bytes[offset++];
    if (type <= previous || (previous === 0 && type === 1) || type >= lengths.length ||
        size !== lengths[type] || offset + size > end) return false;
    offset += size;
    previous = type;
  }
  return previous === 3;
}
