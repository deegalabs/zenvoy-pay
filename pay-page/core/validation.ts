import { hasTestnetOrchard } from "./unified-address.ts";

export class InvalidInvoice extends Error {}
export class MemoTooLong extends InvalidInvoice {}

// ZIP 321 can encode raw bytes, but checkout payments carry the original invoice text.
export function paymentMemo(memo: unknown): string {
  if (typeof memo !== "string") throw new InvalidInvoice("Invalid memo");
  return memo;
}

export function memoBytes(memo: Uint8Array | string): Uint8Array {
  const bytes = typeof memo === "string" ? new TextEncoder().encode(memo) : memo;
  if (!(bytes instanceof Uint8Array)) throw new InvalidInvoice("Invalid memo");
  if (bytes.length > 512) throw new MemoTooLong("Memo must be at most 512 bytes");
  return bytes;
}

export function validateRecipient(address: string): void {
  if (!hasTestnetOrchard(address)) {
    throw new InvalidInvoice("Expected a testnet Unified Address with an Orchard receiver");
  }
}
