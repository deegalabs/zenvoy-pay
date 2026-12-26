import { validNonce } from "./invoice.ts";
import type { Registry } from "./registry.ts";
import { base64url } from "./zip321.ts";

const maxTarget = 8192;
const maxEncoded = Math.ceil(maxTarget * 4 / 3);

export function pageAddress(hash: string, shops: Registry) {
  if (hash.length > maxEncoded + "#1...".length + 64 + 64) return null;
  const parts = hash.split(".");
  if (parts.length !== 4) return null;
  const [version, id, nonce, encoded] = parts;
  const merchant = shops.get(id);
  if (version !== "#1" || !merchant || !validNonce(nonce) ||
      encoded.length > maxEncoded || !/^[A-Za-z0-9_-]+$/.test(encoded)) return null;
  try {
    const raw = atob(encoded.replaceAll("-", "+").replaceAll("_", "/"));
    const bytes = Uint8Array.from(raw, c => c.charCodeAt(0));
    if (base64url(bytes) !== encoded) return null;
    const target = new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(bytes);
    if (!target.startsWith("/") || target.startsWith("//") || /[\p{Cc}\\#]/u.test(target)) return null;
    return { merchant, merchantId: id, nonce, target };
  } catch {
    return null;
  }
}
