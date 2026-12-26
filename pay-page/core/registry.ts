import { validateRecipient } from "./validation.ts";

export type Merchant = Readonly<{
  origin: string;
  name: string;
  address: string;
  supportContact?: string;
}>;
export type Registry = ReadonlyMap<string, Merchant>;

// Public checkout settings only. Add each shop here and rebuild both the page and its policy.
const shops: Record<string, Merchant> = {};

export function registry(entries = shops, development = false): Registry {
  const result = new Map<string, Merchant>();
  for (const [id, { origin, name, address, supportContact }] of Object.entries(entries)) {
    const url = new URL(origin);
    const local = development && url.protocol === "http:" &&
      (url.hostname === "localhost" || url.hostname === "127.0.0.1");
    if (!/^[A-Za-z0-9_-]{1,64}$/.test(id) || url.origin !== origin ||
        (url.protocol !== "https:" && !local) || !/^(?:[a-z0-9.-]+|\[[a-f0-9:]+\])$/.test(url.hostname) ||
        typeof name !== "string" || name.length > 128 || name.trim() !== name ||
        !/^[\p{Script=Latin}0-9][\p{Script=Latin}0-9 ._'&-]*$/u.test(name) || /\p{M}/u.test(name) ||
        (supportContact !== undefined && (typeof supportContact !== "string" || supportContact.length > 128 ||
          !/^[a-z0-9._%+-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)+$/i.test(supportContact)))) {
      throw new Error("Invalid shop settings");
    }
    validateRecipient(address);
    result.set(id, Object.freeze({ origin, name, address, supportContact }));
  }
  return result;
}
