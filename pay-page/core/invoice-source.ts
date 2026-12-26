import {
  clock, InvalidInvoice, invoiceNetwork, states, validNonce, validateInvoice, type Invoice, type State,
} from "./invoice.ts";
import type { Merchant } from "./registry.ts";
export * from "./invoice.ts";

export interface InvoiceSource {
  get(nonce: string, signal?: AbortSignal): Promise<Invoice | null>;
}

// A rejected answer can establish progress, never payment terms.
export function rejectedProgress(state: unknown) {
  return knownState(state) && state !== "CREATED" ? state : undefined;
}

export class InvalidAnswer extends InvalidInvoice {
  progress?: State;
  reportedCreated = false;
  // The answer shows money or a later step that its state denies.
  credited = false;
  mismatch = false;
}

// TESTNET.invoice.max_timeout_secs in crates/core/src/params.rs
export const maxTimeoutSeconds = 300;
export const readTimeoutMs = 10_000;
const maxBytes = 16 * 1024;
const fields = new Set(["result", "state", "challenge", "closes_at_ms", "server_time_ms",
  "payout_amount", "payout_decimals", "invoice_key", "received", "reason", "payout_tx"]);

function object(value: unknown, keys?: string[]): asserts value is Record<string, unknown> {
  if (!value || typeof value !== "object" || Array.isArray(value) ||
      (keys && (Object.keys(value).length !== keys.length || !keys.every(key => Object.hasOwn(value, key))))) {
    throw new InvalidInvoice();
  }
}

// JSON.parse checks the grammar but keeps only the last occurrence of a name.
// Walk the valid JSON tokens as well, including escaped spellings of names.
function readObject(text: string, error: InvalidAnswer) {
  const result: unknown = JSON.parse(text);
  object(result);
  let duplicateState = false;
  let duplicateReceived = false;
  let invalid = false;
  const stack: Set<string>[] = [];
  let inChallenge = false;
  const tokens = /"(?:[^"\\]|\\.)*"(\s*:)?|[{}\[]/g;
  for (const match of text.matchAll(tokens)) {
    const [token, colon] = match;
    // No protocol field holds an array.
    if (token === "[") invalid = true;
    if (token === "{") stack.push(new Set());
    if (token === "}") stack.pop();
    if (!colon) continue;
    const name = JSON.parse(token.slice(0, -colon.length));
    const seen = stack.at(-1)!;
    if (stack.length === 1) inChallenge = name === "challenge";
    if (seen.has(name) && (inChallenge || (stack.length === 1 && fields.has(name)))) {
      invalid = true;
      if (stack.length === 1 && name === "state") duplicateState = true;
      if (stack.length === 1 && name === "received") duplicateReceived = true;
    }
    // Do not let JSON.parse round a fractional version, time or decimal count to an integer.
    if ((inChallenge && (name === "version" || name === "maxTimeoutSeconds")) ||
        (stack.length === 1 && ["closes_at_ms", "server_time_ms", "payout_decimals"].includes(name))) {
      if (!/^\s*[0-9]+\s*[,}]/.test(text.slice(match.index + token.length))) invalid = true;
    }
    seen.add(name);
  }
  const later = duplicateReceived || (Object.hasOwn(result, "received") && result.received !== "0") ||
    Object.hasOwn(result, "reason") || Object.hasOwn(result, "payout_tx");
  error.reportedCreated = result.state === "CREATED";
  error.credited = duplicateState || later;
  error.progress = rejectedProgress(result.state) ?? (duplicateState || (error.reportedCreated && later) ? "UNDERPAID" : undefined);
  if (invalid) throw error;
  return result;
}

function knownState(value: unknown): value is State {
  return typeof value === "string" && states.includes(value as State);
}

function amount(value: unknown, zero = false) {
  if (typeof value !== "string" || !/^(0|[1-9][0-9]*)$/.test(value) || (!zero && value === "0")) {
    throw new InvalidInvoice();
  }
  return BigInt(value);
}

function decode(body: Uint8Array, requestedAt: Invoice["requestedAt"], nonce: string, merchant: Merchant): Invoice | null {
  const error = new InvalidAnswer();
  try {
    const data = readObject(new TextDecoder("utf-8", { fatal: true, ignoreBOM: true }).decode(body), error);
    const { result, state, challenge } = data;
    if (result === "none" && !Object.keys(data).some(key => key !== "result" && fields.has(key))) return null;
    if (result !== "invoice" || !knownState(state)) throw error;
    object(challenge, ["scheme", "network", "asset", "amount", "payTo", "maxTimeoutSeconds", "extra"]);
    const { extra, network, payTo } = challenge;
    object(extra, ["memoBinding"]);
    const binding = extra.memoBinding;
    object(binding, ["nonce", "version"]);
    // Another invoice's answer stops checkout but says nothing about this one's progress.
    if (binding.nonce !== nonce) error.progress = undefined;
    if (binding.nonce !== nonce || binding.version !== 1 || network !== invoiceNetwork ||
        challenge.scheme !== "exact" || challenge.asset !== "ZEC" || challenge.maxTimeoutSeconds !== maxTimeoutSeconds ||
        payTo !== merchant.address) {
      error.mismatch = true;
      throw error;
    }

    const received = state === "UNDERPAID" || state === "UNDER_REVIEW";
    if (received !== Object.hasOwn(data, "received") ||
        (state === "UNDER_REVIEW") !== Object.hasOwn(data, "reason") ||
        (state !== "SETTLED" && Object.hasOwn(data, "payout_tx"))) throw error;

    // Select only protocol fields. validateInvoice checks the decoded types and bounds.
    const invoice = {
      state, nonce, network, address: payTo, amountZatoshis: amount(challenge.amount),
      expiresAt: data.closes_at_ms, serverTimeMs: data.server_time_ms, requestedAt,
      payoutAmount: amount(data.payout_amount), payoutDecimals: data.payout_decimals, invoiceKey: data.invoice_key,
      ...(received && { receivedZatoshis: amount(data.received, true) }),
      ...(state === "UNDER_REVIEW" && { reason: data.reason }),
      ...(Object.hasOwn(data, "payout_tx") && { payoutTx: data.payout_tx }),
    } as Invoice;
    validateInvoice(invoice, nonce);
    return invoice;
  } catch {
    throw error;
  }
}

async function readBody(response: Response) {
  const type = response.headers.get("content-type")?.split(";", 1)[0].trim().toLowerCase();
  if (response.status !== 200 || type !== "application/json") throw new Error("No invoice answer");
  if (!response.body || Number(response.headers.get("content-length")) > maxBytes) throw new InvalidInvoice();
  const reader = response.body.getReader();
  const buffer = new Uint8Array(maxBytes);
  let size = 0;
  while (true) {
    const { done, value } = await reader.read();
    if (done) return buffer.subarray(0, size);
    if (size + value.length > maxBytes) throw new InvalidInvoice();
    buffer.set(value, size);
    size += value.length;
  }
}

export class HttpInvoiceSource implements InvoiceSource {
  #merchant: Merchant;

  constructor(merchant: Merchant) {
    this.#merchant = merchant;
  }

  async get(nonce: string, caller?: AbortSignal): Promise<Invoice | null> {
    if (!validNonce(nonce)) throw new InvalidInvoice();
    const controller = new AbortController();
    const signal = caller ? AbortSignal.any([caller, controller.signal]) : controller.signal;
    const timer = setTimeout(() => controller.abort(), readTimeoutMs);
    try {
      signal.throwIfAborted();
      const requestedAt = clock();
      const response = await fetch(this.#merchant.origin + "/.zenvoy/v1/invoice", {
        method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ nonce }),
        credentials: "omit", cache: "no-store", redirect: "error", referrerPolicy: "no-referrer", signal,
      });
      const body = await readBody(response);
      signal.throwIfAborted();
      return decode(body, requestedAt, nonce, this.#merchant);
    } catch (error) {
      controller.abort();
      if (error instanceof InvalidInvoice) throw error;
      throw new Error("Invoice read failed");
    } finally {
      clearTimeout(timer);
    }
  }
}
