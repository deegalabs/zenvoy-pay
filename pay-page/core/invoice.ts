import table from "../../spec/vectors/states.json" with { type: "json" };
import { InvalidInvoice, validateRecipient } from "./validation.ts";
import { amountZec } from "./zip321.ts";
export { InvalidInvoice, MemoTooLong } from "./validation.ts";

// Section 3 of the facilitator spec owns the states. This page reads the same file as the facilitator's tests.
export type State = keyof typeof table.states;
const graph: Record<State, { payable: boolean; next: readonly string[] }> = table.states;
export const states = Object.keys(graph) as State[];

export type ReviewReason = "late" | "dropped" | "underpaid";
export const reviewReasons = table.review_reasons;

export const paymentNetwork = "testnet";
export const invoiceNetwork = `zcash:${paymentNetwork}`;

export const clock = () => ({ mono: performance.now(), wall: Date.now() });
export const openCutoff = () => ({ mono: Infinity, wall: Infinity });
type Time = ReturnType<typeof clock>;

type Quote = {
  nonce: string;
  network: string;
  amountZatoshis: bigint;
  address: string;
  expiresAt: number; // closes_at_ms, for display and pinning
  serverTimeMs: number;
  requestedAt: Time;
  payoutAmount: bigint;
  payoutDecimals: number;
  invoiceKey: string;
};

export type Invoice = Quote & (
  | { state: Exclude<State, "UNDERPAID" | "UNDER_REVIEW" | "SETTLED"> }
  | { state: "UNDERPAID"; receivedZatoshis: bigint }
  | { state: "UNDER_REVIEW"; reason: ReviewReason; receivedZatoshis: bigint }
  | { state: "SETTLED"; payoutTx?: string }
);

export const asksForPayment = (state: State) => graph[state].payable;
// Also for a record that failed validation: a known state that ends payment counts whatever its details are.
export const endsPayment = (state: State) => states.includes(state) && !asksForPayment(state);
export const isFinal = (state: State) => graph[state].next.length === 0;

// Polls can skip intermediate states, so every state that a path leads to is accepted.
function canReach(from: State, to: State): boolean {
  const reached = new Set<string>([from]);
  // The loop also visits the states that it adds.
  for (const state of reached) for (const next of graph[state as State].next) reached.add(next);
  return reached.has(to);
}

export function regressed(previous: State, next: State): boolean {
  return !canReach(previous, next);
}

export function validNonce(value: unknown): value is string {
  return typeof value === "string" && /^[A-Za-z0-9_-]{1,64}$/.test(value);
}

export function invoiceMemo(nonce: string): string {
  if (!validNonce(nonce)) throw new InvalidInvoice("Invalid nonce");
  return `x402:v1:nonce=${nonce}`;
}

const hash = (value: unknown) => typeof value === "string" && /^0x[0-9a-f]{64}$/.test(value);
const time = (value: number) => Number.isSafeInteger(value) && value >= 0 && value <= 8_640_000_000_000_000;

export function validateInvoice(invoice: Invoice, requestedNonce: string): void {
  if (!validNonce(requestedNonce) || invoice.nonce !== requestedNonce || invoice.network !== invoiceNetwork ||
      !states.includes(invoice.state) || !time(invoice.expiresAt) || !time(invoice.serverTimeMs) ||
      !Number.isFinite(invoice.requestedAt?.mono) || !Number.isFinite(invoice.requestedAt.wall) ||
      invoice.expiresAt - invoice.serverTimeMs > 2_147_483_647 ||
      typeof invoice.amountZatoshis !== "bigint" || !hash(invoice.invoiceKey) ||
      typeof invoice.payoutAmount !== "bigint" || invoice.payoutAmount <= 0n ||
      !Number.isInteger(invoice.payoutDecimals) || invoice.payoutDecimals < 0 || invoice.payoutDecimals > 255 ||
      (invoice.state === "UNDER_REVIEW" && !reviewReasons.includes(invoice.reason)) ||
      (invoice.state === "SETTLED" && invoice.payoutTx !== undefined && !hash(invoice.payoutTx))) {
    throw new InvalidInvoice();
  }
  if (invoice.state === "UNDERPAID" || invoice.state === "UNDER_REVIEW") {
    const received = invoice.receivedZatoshis;
    if (typeof received !== "bigint" || received < 0n || received >= (1n << 64n)) throw new InvalidInvoice();
  }
  validateRecipient(invoice.address);
  try {
    amountZec(invoice.amountZatoshis);
  } catch {
    throw new InvalidInvoice();
  }
}

export function payoutExplorer(invoice: Invoice & { state: "SETTLED" }): URL | null {
  return hash(invoice.payoutTx) ? new URL("https://testnet.bscscan.com/tx/" + invoice.payoutTx) : null;
}

// A checkout shares the earliest cutoff across reads. Measure from the request
// on both clocks and carry any time spent asleep onto the monotonic clock.
export function remainingMs(invoice: Invoice, now = clock(), cutoff = openCutoff()) {
  const duration = invoice.expiresAt - invoice.serverTimeMs;
  cutoff.wall = Math.min(cutoff.wall, invoice.requestedAt.wall + duration);
  cutoff.mono = Math.min(cutoff.mono, invoice.requestedAt.mono + duration, now.mono + (cutoff.wall - now.wall));
  return cutoff.mono - now.mono;
}

export function canPay(invoice: Invoice, now = clock()): boolean {
  return invoice.network === invoiceNetwork && remainingMs(invoice, now) > 0 &&
    asksForPayment(invoice.state) && due(invoice) > 0n;
}

export function due(invoice: Invoice): bigint {
  if (invoice.state !== "UNDERPAID") return invoice.amountZatoshis;
  return invoice.receivedZatoshis >= invoice.amountZatoshis ? 0n : invoice.amountZatoshis - invoice.receivedZatoshis;
}
