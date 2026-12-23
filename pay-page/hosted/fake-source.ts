import { invoiceMemo, type Invoice, type InvoiceSource, type State } from "../core/invoice-source.ts";

export const sampleNonce = "report-7J4D-6TW3";
// Public Orchard test vector re-encoded for testnet.
export const sampleAddress = "utest1s0semzm63sl8yj93kaasfedgah46y82yv0yn475vgjwy02qx934s522yl3zxu8hevvlszypejmd2ldmns7qyl5vn3x3pmv27psfyvl90";
const progress = ["SEEN", "CONFIRMED", "SETTLING", "SETTLED"] as const;

export class FakeInvoiceSource implements InvoiceSource {
  state: State;
  expiresAt: number;
  sentAt?: number;

  constructor(state: State = "CREATED", now = Date.now()) {
    this.state = state;
    this.expiresAt = state === "EXPIRED" ? now - 60_000 : now + 600_000;
  }

  simulatePayment() {
    this.sentAt = Date.now();
  }

  async get(nonce: string): Promise<Invoice | null> {
    if (nonce !== sampleNonce) return null;
    const now = Date.now();
    if (this.sentAt !== undefined) {
      this.state = progress[Math.min(3, Math.floor((now - this.sentAt) / 4000))];
    }
    const quote = {
      nonce,
      network: "testnet",
      merchant: "api.example.com",
      supportContact: "support@example.com",
      resource: "Market report",
      address: sampleAddress,
      memo: invoiceMemo(nonce),
      amountZatoshis: 4_120_000n,
      expiresAt: this.expiresAt,
      payout: { amount: "2.00 tUSDT", chain: "BSC", network: "testnet", assetLabel: "Mock token" },
    };
    switch (this.state) {
      case "UNDERPAID":
        return { ...quote, state: this.state, receivedZatoshis: 4_000_000n };
      case "UNDER_REVIEW":
        return {
          ...quote, state: this.state, reason: "underpaid", receivedZatoshis: 4_000_000n,
          transactionIds: ["5c1e90ab".repeat(8)],
        };
      case "SETTLED":
        return {
          ...quote, state: this.state,
          invoiceKey: "0x" + "7f32d1a4".repeat(8),
          explorerUrl: "https://testnet.bscscan.com/tx/0x" + "ab12cd34".repeat(8),
        };
      default:
        return { ...quote, state: this.state };
    }
  }
}
