import { validateRecipient } from "./validation.ts";

export type Merchant = Readonly<{
  origin: string;
  name: string;
  address: string;
  supportContact?: string;
}>;
export type Registry = ReadonlyMap<string, Merchant>;

// Public checkout settings only. Add each shop here and rebuild both the page and its policy.
const shops: [string, Merchant][] = [];

export function registry(entries: typeof shops | Record<string, Merchant> = shops, development = false): Registry {
  const result = new Map<string, Merchant>();
  const origins = new Set<string>();
  const addresses = new Set<string>();
  const names = new Set<string>();
  for (const [id, { origin, name, address, supportContact }] of Array.isArray(entries) ? entries : Object.entries(entries)) {
    const url = new URL(origin);
    const local = development && url.protocol === "http:" &&
      (url.hostname === "localhost" || url.hostname === "127.0.0.1");
    if (typeof id !== "string" || !/^[A-Za-z0-9_-]{1,64}$/.test(id) || url.origin !== origin ||
        (url.protocol !== "https:" && !local) || !/^[a-z0-9.-]+$/.test(url.hostname) ||
        typeof name !== "string" || name.length > 128 || name.trim() !== name ||
        !/^[\p{Script=Latin}0-9][\p{Script=Latin}0-9 ._'&-]*$/u.test(name) || /\p{M}/u.test(name) ||
        (supportContact !== undefined && (typeof supportContact !== "string" || supportContact.length > 128 ||
          !/^[a-z0-9._%+-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)+$/i.test(supportContact)))) {
      throw new Error("Invalid shop settings");
    }
    validateRecipient(address);
    // Names with outer spaces were already rejected above.
    const key = name.toLowerCase();
    if (result.has(id) || origins.has(origin) || addresses.has(address) || names.has(key)) {
      throw new Error("Duplicate shop settings");
    }
    origins.add(origin);
    addresses.add(address);
    names.add(key);
    result.set(id, Object.freeze({ origin, name, address, supportContact }));
  }
  return result;
}
