import table from "../../spec/vectors/states.json" with { type: "json" };
import { InvalidInvoice, memoBytes, validateRecipient } from "./validation.ts";
import { amountZec } from "./zip321.ts";
export { InvalidInvoice, MemoTooLong } from "./validation.ts";

// Section 3 of the facilitator spec owns the states. This page reads the same file as the facilitator's tests.
export type State = keyof typeof table.states;
const graph: Record<State, { payable: boolean; next: readonly string[] }> = table.states;
export const states = Object.keys(graph) as State[];

export const reviewReasons = ["late", "dropped", "underpaid"] as const;
export type ReviewReason = typeof reviewReasons[number];

type Quote = {
  nonce: string;
  network: string;
  merchant: string;
  resource: string;
  supportContact?: string;
  amountZatoshis: bigint;
  address: string;
  memo: string;
  expiresAt: number; // Unix milliseconds
  payout: { chain: string; network: string; amount: string; assetLabel: string };
};

export type Invoice = Quote & (
  | { state: Exclude<State, "UNDERPAID" | "UNDER_REVIEW" | "SETTLED"> }
  | { state: "UNDERPAID"; receivedZatoshis: bigint }
  | { state: "UNDER_REVIEW"; reason: ReviewReason; transactionIds: string[]; receivedZatoshis: bigint }
  | { state: "SETTLED"; explorerUrl: string; invoiceKey: string }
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

export function regressed(previous: Invoice, next: Invoice): boolean {
  return (previous.state === "UNDERPAID" && next.state === "UNDERPAID" &&
      next.receivedZatoshis < previous.receivedZatoshis) ||
    !canReach(previous.state, next.state);
}

export interface InvoiceSource {
  get(nonce: string, signal?: AbortSignal): Promise<Invoice | null>;
}

export class HttpInvoiceSource implements InvoiceSource {
  async get(_nonce: string): Promise<Invoice> {
    throw new Error("not wired yet");
  }
}

export function invoiceMemo(nonce: string): string {
  if (typeof nonce !== "string" || !/^[A-Za-z0-9_-]{1,64}$/.test(nonce)) {
    throw new InvalidInvoice("Invalid nonce");
  }
  return `x402:v1:nonce=${nonce}`;
}

// Restrict names to precomposed Latin text and simple punctuation. Keep
// contact information, token denominations and receipt IDs out of free text.
function displayText(value: unknown): boolean {
  return typeof value === "string" && value.length <= 128 &&
    /^[\p{Script=Latin}0-9][\p{Script=Latin}0-9 ._'&-]*$/u.test(value) &&
    !/\p{M}/u.test(value) && value === value.trim();
}

function validContact(value: unknown): boolean {
  return typeof value === "string" && value.length <= 128 &&
    /^[a-z0-9._%+-]+@[a-z0-9-]+(?:\.[a-z0-9-]+)+$/i.test(value);
}

function supportedPayout({ payout }: Invoice): boolean {
  return payout?.assetLabel === "Mock token" && typeof payout.amount === "string" &&
    payout.amount.length <= 128 && /^(?:0|[1-9][0-9]*)(?:\.[0-9]+)? tUSDT$/.test(payout.amount) &&
    /[1-9]/.test(payout.amount);
}

// The payments found so far. A dropped payment can leave nothing received.
function validReview({ reason, transactionIds, receivedZatoshis }: Invoice & { state: "UNDER_REVIEW" }) {
  if (receivedZatoshis !== 0n) amountZec(receivedZatoshis);
  return reviewReasons.includes(reason) && typeof receivedZatoshis === "bigint" &&
    Array.isArray(transactionIds) && transactionIds.length > 0 &&
    new Set(transactionIds).size === transactionIds.length &&
    Array.from(transactionIds).every(id => typeof id === "string" && /^[0-9a-f]{64}$/.test(id));
}

// Keep a payable deadline within one browser timer interval.
export const maxDelay = 2_147_483_647;

export const paymentNetwork = "testnet";

function supportedRoute({ network, payout }: Invoice) {
  return network === paymentNetwork && payout?.chain === "BSC" && payout.network === "testnet";
}

export function validateInvoice(invoice: Invoice, requestedNonce: string, now = Date.now()): void {
  const expected = invoiceMemo(requestedNonce);
  memoBytes(invoice.memo);
  if (invoice.nonce !== requestedNonce || invoice.memo !== expected ||
      !states.includes(invoice.state) || !Number.isFinite(new Date(invoice.expiresAt).valueOf()) ||
      typeof invoice.expiresAt !== "number" || invoice.expiresAt - now > maxDelay ||
      typeof invoice.amountZatoshis !== "bigint" ||
      (invoice.supportContact !== undefined && !validContact(invoice.supportContact)) ||
      !displayText(invoice.merchant) || !displayText(invoice.resource) || !supportedPayout(invoice) ||
      !supportedRoute(invoice)) {
    throw new InvalidInvoice();
  }
  try {
    validateRecipient(invoice.address);
    amountZec(invoice.amountZatoshis);
    if (invoice.state === "UNDERPAID") {
      amountZec(invoice.receivedZatoshis);
      amountZec(due(invoice));
    }
    if (invoice.state === "UNDER_REVIEW" && !validReview(invoice)) throw new InvalidInvoice();
    if (invoice.state === "SETTLED" && (typeof invoice.invoiceKey !== "string" ||
        !/^0x[0-9a-fA-F]{64}$/.test(invoice.invoiceKey))) throw new InvalidInvoice();
  } catch {
    throw new InvalidInvoice();
  }
}

export function payoutExplorer(invoice: Invoice & { state: "SETTLED" }): URL | null {
  if (!supportedRoute(invoice) || typeof invoice.explorerUrl !== "string" ||
      !/^https:\/\/testnet\.bscscan\.com\/tx\/0x[0-9a-f]{64}$/.test(invoice.explorerUrl)) return null;
  return new URL(invoice.explorerUrl);
}

export function paymentWindowOpen(invoice: Invoice, now: number): boolean {
  return now < invoice.expiresAt;
}

export function canPay(invoice: Invoice, now = Date.now()): boolean {
  return supportedRoute(invoice) && paymentWindowOpen(invoice, now) && asksForPayment(invoice.state);
}

export function due(invoice: Invoice): bigint {
  return invoice.state === "UNDERPAID"
    ? invoice.amountZatoshis - invoice.receivedZatoshis
    : invoice.amountZatoshis;
}
