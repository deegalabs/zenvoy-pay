import { amountZec, zip321 } from "./zip321.ts";

export const states = [
  "CREATED", "SEEN", "CONFIRMED", "SETTLING", "SETTLED", "EXPIRED", "UNDERPAID", "FAILED_PAYOUT",
] as const;
export type State = typeof states[number];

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
  | { state: Exclude<State, "UNDERPAID" | "SETTLED"> }
  | { state: "UNDERPAID"; receivedZatoshis: bigint }
  | { state: "SETTLED"; explorerUrl: string; invoiceKey: string }
);

// Polls can skip intermediate states. A closed invoice has no successors.
const stages: Record<State, number> = {
  CREATED: 0, UNDERPAID: 1, SEEN: 2, CONFIRMED: 3, SETTLING: 4,
  FAILED_PAYOUT: 5, SETTLED: 6, EXPIRED: 6,
};

export function regressed(previous: Invoice, next: Invoice): boolean {
  return (previous.state === "UNDERPAID" && next.state === "UNDERPAID" &&
      next.receivedZatoshis < previous.receivedZatoshis) ||
    stages[next.state] < stages[previous.state] ||
    (next.state === "EXPIRED" && stages[previous.state] >= stages.SEEN);
}

export interface InvoiceSource {
  get(nonce: string, signal?: AbortSignal): Promise<Invoice | null>;
}

export class HttpInvoiceSource implements InvoiceSource {
  async get(_nonce: string): Promise<Invoice> {
    throw new Error("not wired yet");
  }
}

export class InvalidInvoice extends Error {}
export class MemoTooLong extends InvalidInvoice {}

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

// Keep a payable deadline within one browser timer interval.
const maxDelay = 2_147_483_647;

function supportedRoute({ network, payout }: Invoice) {
  return network === "testnet" && payout?.chain === "BSC" && payout.network === "testnet";
}

export function validateInvoice(invoice: Invoice, requestedNonce: string, now = Date.now()): void {
  const expected = invoiceMemo(requestedNonce);
  if (new TextEncoder().encode(invoice.memo).length > 512) throw new MemoTooLong();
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
    zip321(invoice.address, invoice.amountZatoshis, invoice.memo);
    if (invoice.state === "UNDERPAID") {
      amountZec(invoice.receivedZatoshis);
      amountZec(invoice.amountZatoshis - invoice.receivedZatoshis);
    }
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

export function canPay(invoice: Invoice, now = Date.now()): boolean {
  return supportedRoute(invoice) && now < invoice.expiresAt &&
    (invoice.state === "CREATED" || invoice.state === "UNDERPAID");
}

export function due(invoice: Invoice): bigint {
  return invoice.state === "UNDERPAID"
    ? invoice.amountZatoshis - invoice.receivedZatoshis
    : invoice.amountZatoshis;
}
