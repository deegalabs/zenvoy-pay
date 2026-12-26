const prefix = "zenvoy:pending:";

export async function pendingKey(nonce: string, merchantId = "") {
  const data = new TextEncoder().encode(merchantId + ":" + nonce);
  const hash = await crypto.subtle.digest("SHA-256", data);
  return prefix + Array.from(new Uint8Array(hash), byte => byte.toString(16).padStart(2, "0")).join("");
}

function live(value: string | null) {
  return value !== null && (!/^\d+$/.test(value) || Date.now() - Number(value) < 86_400_000);
}

export class Pending {
  unavailable = false;
  #key?: string;
  #written?: string;

  async load(nonce: string, merchantId?: string) {
    try {
      const storage = window.localStorage;
      for (let i = storage.length - 1; i >= 0; i--) {
        const key = storage.key(i);
        if (key?.startsWith(prefix) && !live(storage.getItem(key))) storage.removeItem(key);
      }
      this.#key = await pendingKey(nonce, merchantId);
      return live(storage.getItem(this.#key));
    } catch {
      this.unavailable = true;
      return true;
    }
  }

  matches(event: StorageEvent) {
    return event.key === this.#key && live(event.newValue);
  }

  claim() {
    try {
      if (!this.#key || live(window.localStorage.getItem(this.#key))) return false;
      const value = String(Date.now());
      window.localStorage.setItem(this.#key, value);
      this.#written = value;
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
      return true;
    } catch {
      // A stale marker keeps the next load blocked.
      return false;
    }
  }
}
