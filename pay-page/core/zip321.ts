import { hasTestnetOrchard } from "./unified-address.ts";

const UNIT = 100_000_000n;
const MAX_ZATOSHIS = 21_000_000n * UNIT;

function positive(value: bigint): bigint {
  if (value <= 0n || value > MAX_ZATOSHIS) throw new RangeError("Invalid Zcash amount");
  return value;
}

export function amountZec(zatoshis: bigint | number): string {
  if (typeof zatoshis !== "bigint" && !Number.isSafeInteger(zatoshis)) {
    throw new RangeError("Expected whole zatoshis");
  }
  const value = positive(BigInt(zatoshis));
  const fraction = (value % UNIT).toString().padStart(8, "0").replace(/0+$/, "");
  return String(value / UNIT) + (fraction ? "." + fraction : "");
}

export function parseAmount(decimal: string): bigint {
  if (typeof decimal !== "string" || !/^[0-9]+(?:\.[0-9]{1,8})?$/.test(decimal)) {
    throw new RangeError("Expected a decimal ZEC amount with up to eight fractional digits");
  }
  const [whole, fraction = ""] = decimal.split(".");
  return positive(BigInt(whole) * UNIT + BigInt(fraction.padEnd(8, "0")));
}

export function encodeMemo(memo: Uint8Array | string): string {
  const bytes = typeof memo === "string" ? new TextEncoder().encode(memo) : memo;
  if (!(bytes instanceof Uint8Array) || bytes.length > 512) {
    throw new RangeError("Memo must be at most 512 bytes");
  }
  return btoa(String.fromCharCode(...bytes)).replaceAll("+", "-").replaceAll("/", "_").replace(/=+$/, "");
}

// ZIP 321, single payment. The wallet checks the receiver key.
export function zip321(address: string, zatoshis: bigint | number, memo: Uint8Array | string): string {
  if (!hasTestnetOrchard(address)) {
    throw new Error("Expected a testnet Unified Address with an Orchard receiver");
  }
  return `zcash:${address}?amount=${amountZec(zatoshis)}&memo=${encodeMemo(memo)}`;
}
