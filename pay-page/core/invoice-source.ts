import { amountZec, zip321 } from "./zip321.ts";

export const states = [
  "CREATED", "SEEN", "CONFIRMED", "SETTLING", "SETTLED", "EXPIRED", "UNDERPAID", "FAILED_PAYOUT",
] as const;
export type State = typeof states[number];

type Quote = {
  nonce: string;
  merchant: string;
  resource: string;
  amountZatoshis: bigint;
  address: string;
  memo: string;
  expiresAt: number; // Unix milliseconds
  payout: { chain: string; amount: string; assetLabel: string };
};

export type Invoice = Quote & (
  | { state: Exclude<State, "UNDERPAID" | "SETTLED"> }
  | { state: "UNDERPAID"; receivedZatoshis: bigint }
  | { state: "SETTLED"; explorerUrl: string; invoiceKey: string }
);

export interface InvoiceSource {
  get(nonce: string): Promise<Invoice | null>;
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

export function validateInvoice(invoice: Invoice, requestedNonce: string): void {
  const expected = invoiceMemo(requestedNonce);
  if (new TextEncoder().encode(invoice.memo).length > 512) throw new MemoTooLong();
  if (invoice.nonce !== requestedNonce || invoice.memo !== expected ||
      !states.includes(invoice.state) || !Number.isFinite(new Date(invoice.expiresAt).valueOf()) ||
      typeof invoice.expiresAt !== "number" || typeof invoice.amountZatoshis !== "bigint" ||
      ![invoice.merchant, invoice.resource, invoice.payout?.chain, invoice.payout?.amount,
        invoice.payout?.assetLabel].every(value => typeof value === "string" && value.trim())) {
    throw new InvalidInvoice();
  }
  try {
    zip321(invoice.address, invoice.amountZatoshis, invoice.memo);
    if (invoice.state === "UNDERPAID") {
      amountZec(invoice.receivedZatoshis);
      amountZec(invoice.amountZatoshis - invoice.receivedZatoshis);
    }
    if (invoice.state === "SETTLED") {
      const url = new URL(invoice.explorerUrl);
      if (url.protocol !== "https:" || url.username || url.password || !invoice.invoiceKey.trim()) {
        throw new InvalidInvoice();
      }
    }
  } catch {
    throw new InvalidInvoice();
  }
}

export function canPay(invoice: Invoice, now = Date.now()): boolean {
  return (invoice.state === "CREATED" || invoice.state === "UNDERPAID") && now < invoice.expiresAt;
}

export function due(invoice: Invoice): bigint {
  return invoice.state === "UNDERPAID"
    ? invoice.amountZatoshis - invoice.receivedZatoshis
    : invoice.amountZatoshis;
}
