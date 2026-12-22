import { invoiceMemo, type Invoice, type InvoiceSource, type State } from "../core/invoice-source.ts";

export const sampleNonce = "report-7J4D-6TW3";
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
    } else if (now >= this.expiresAt && (this.state === "CREATED" || this.state === "UNDERPAID")) {
      this.state = "EXPIRED";
    }
    const quote = {
      nonce,
      merchant: "api.example.com",
      resource: "Market report",
      address: "utest1dv657xymyvr36zmnx8m0wtg9mtnqdhx7pqs6q73caxhnmnc2cr7tqkw0cf4et4l9ed6cftt28n2cxrcfxyhph32k3jv6204wzek6gh87y365r2q6awpv6u6vx8m8x9q6av5ve6dqxw2",
      memo: invoiceMemo(nonce),
      amountZatoshis: 4_120_000n,
      expiresAt: this.expiresAt,
      payout: { amount: "2.00 tUSDT", chain: "BSC", assetLabel: "Mock token" },
    };
    switch (this.state) {
      case "UNDERPAID":
        return { ...quote, state: this.state, receivedZatoshis: 4_000_000n };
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
