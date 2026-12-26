import { regressed, rejectedProgress, type State } from "../core/invoice-source.ts";

const prefix = "zenvoy:pending:";
const progressPrefix = "zenvoy:progress:";

export async function invoiceKeys(nonce: string, merchantId = "") {
  const data = new TextEncoder().encode(merchantId + ":" + nonce);
  const hash = await crypto.subtle.digest("SHA-256", data);
  const id = Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, "0")).join("");
  return { marker: prefix + id, progress: progressPrefix + id };
}

function live(value: string | null) {
  return value !== null && (!/^\d+$/.test(value) || Date.now() - Number(value) < 86_400_000);
}

// Missing or expired records are absent. Keep corrupt records so they cannot reopen payment.
function progress(value: string | null) {
  if (value === null) return;
  const parts = /^(0|[1-9]\d{0,15}):([A-Z_]+):(0|[1-9]\d{0,19})$/.exec(value);
  const state = rejectedProgress(parts?.[2]);
  if (!parts || !state) return null;
  const highest = BigInt(parts[3]);
  if (highest >= (1n << 64n)) return null;
  // The clock moved back. Keep the progress, but do not request payment on its account.
  const future = Number(parts[1]) > Date.now();
  if (live(parts[1])) return { state, highest, future };
}

// Serialize cleanup and read-modify-write across tabs where Web Locks are available.
function locked<T>(action: () => T) {
  return window.navigator?.locks ? window.navigator.locks.request(progressPrefix, action) : action();
}

export class Pending {
  unavailable = false;
  marked = false;
  invalid = false;
  state?: State;
  highest = 0n;
  #key?: string;
  #progressKey?: string;
  #written?: string;
  #corrupt = false;

  #rememberMarker(value: string | null) {
    if (!live(value)) return false;
    this.marked = true;
    return true;
  }

  async load(nonce: string, merchantId?: string) {
    try {
      const keys = await invoiceKeys(nonce, merchantId);
      this.#key = keys.marker;
      this.#progressKey = keys.progress;
      return await locked(() => {
        const storage = window.localStorage;
        this.#rememberMarker(storage.getItem(keys.marker));
        this.#sync();
        for (let i = storage.length - 1; i >= 0; i--) {
          const key = storage.key(i);
          if (key?.startsWith(prefix) && !live(storage.getItem(key))) storage.removeItem(key);
          if (key?.startsWith(progressPrefix) && progress(storage.getItem(key)) === undefined) storage.removeItem(key);
        }
        // Check last: cleanup may free space. Reads can work where writes fail.
        // The probe is longer than any record.
        const probe = "zenvoy:probe:" + keys.progress;
        storage.setItem(probe, probe);
        storage.removeItem(probe);
        // claim() does not wait for this lock.
        this.#rememberMarker(storage.getItem(keys.marker));
        return this.marked;
      });
    } catch {
      this.#recover();
      this.unavailable = true;
      return true;
    }
  }

  // The lock or one record can fail while the other record is still readable.
  #recover() {
    try { if (this.#key) this.#rememberMarker(window.localStorage.getItem(this.#key)); } catch { /* unreadable */ }
    try { this.#sync(); } catch { /* unreadable */ }
  }

  #sync() {
    if (!this.#progressKey || this.unavailable) return;
    const stored = progress(window.localStorage.getItem(this.#progressKey));
    this.#take(stored);
    return stored !== undefined;
  }

  #take(stored: ReturnType<typeof progress>) {
    this.#corrupt = stored === null;
    this.invalid = this.#corrupt || !!stored?.future;
    if (!stored || (this.state && regressed(this.state, stored.state))) return;
    this.state = stored.state;
    if (stored.highest > this.highest) this.highest = stored.highest;
  }

  async advance(next: State, received = 0n) {
    const update = () => {
      const stored = this.#sync();
      if (this.state && regressed(this.state, next)) return false;
      const changed = next !== this.state || received > this.highest;
      this.state = next;
      if (received > this.highest) this.highest = received;
      if ((!stored || changed) && next !== "CREATED" && !this.#corrupt && !this.unavailable) {
        window.localStorage.setItem(this.#progressKey!, Date.now() + ":" + next + ":" + this.highest);
      }
      return true;
    };
    try {
      return await locked(update);
    } catch {
      this.unavailable = true;
      return update();
    }
  }

  progressChanged(event: StorageEvent) {
    if (event.key !== this.#progressKey || !event.newValue) return;
    const reported = progress(event.newValue);
    if (reported === undefined) return;
    try {
      const stored = progress(window.localStorage.getItem(event.key));
      if (stored === undefined) return "missing";
      // Another write may have replaced the reported record. Take both, the stored one last.
      this.#take(reported);
      this.#take(stored);
    } catch {
      this.unavailable = true;
      this.#take(reported);
    }
    return "updated";
  }

  matches(event: StorageEvent) {
    return event.key === this.#key && this.#rememberMarker(event.newValue);
  }

  claim() {
    try {
      if (!this.#key || this.#rememberMarker(window.localStorage.getItem(this.#key))) return false;
      const value = String(Date.now());
      window.localStorage.setItem(this.#key, value);
      this.#written = value;
      this.marked = true;
      return true;
    } catch {
      this.unavailable = true;
      return false;
    }
  }

  clear() {
    try {
      if (!this.#key || !this.#written || window.localStorage.getItem(this.#key) !== this.#written) return false;
      window.localStorage.removeItem(this.#key);
      this.#written = undefined;
      this.marked = false;
      return true;
    } catch {
      // A stale marker keeps the next load blocked.
      return false;
    }
  }
}
