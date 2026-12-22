import { states, type InvoiceSource } from "../core/invoice-source.ts";
import type { CheckoutOptions } from "../ui/checkout.ts";
import { encodeQr } from "../ui/qr.ts";
import { noirWallet } from "../wallets/noir.ts";
import { WalletError } from "../wallets/types.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";
import { FakeInvoiceSource, sampleNonce } from "./fake-source.ts";

const exceptions = ["DECLINED", "UNKNOWN", "MISSING_WALLET", "WRONG_NETWORK", "NO_HANDLER"] as const;

export function demoOptions(params: URLSearchParams): CheckoutOptions {
  const scene = params.get("state") ?? "CREATED";
  const state = states.find(value => value === scene);
  const initialIssue = exceptions.find(value => value === scene);
  const fake = new FakeInvoiceSource(state);
  const source: InvoiceSource = {
    async get(nonce) {
      if (scene === "LOADING") return new Promise(() => {});
      if (scene === "OFFLINE") throw new Error("Demo offline");
      if (scene === "EMPTY") return null;
      const invoice = await fake.get(nonce);
      if (invoice && scene === "INVALID_MEMO") return { ...invoice, memo: "x".repeat(513) };
      if (!state && !initialIssue) return null;
      return invoice;
    },
  };

  // A handoff only advances the fake source. No wallet extension or URI handler is invoked.
  const wallet = params.get("wallet");
  function simulate() {
    if (wallet === "declined") throw new WalletError("DECLINED");
    if (wallet === "unknown") throw new WalletError("UNKNOWN");
    fake.simulatePayment();
  }
  return {
    notices: {
      invoice: "Sample invoice · No funds move in this preview.",
      review: "Fictional address · No funds move in this preview.",
      receipt: "Sample payout · No transaction was broadcast.",
    },
    nonce: params.get("nonce") ?? sampleNonce,
    source, initialIssue, walletName: "NoirWallet", detected: wallet !== "missing",
    browser: noirWallet(wallet === "missing" ? undefined : {
      async connect() {},
      async network() { return wallet === "mainnet" ? "mainnet" : "testnet"; },
      zcash: { async sendTransaction() {
        simulate();
        return { txid: "demo" };
      } },
    }),
    mobile: zip321Wallet(() => {
      if (wallet === "no-handler") throw new WalletError("NO_HANDLER");
      simulate();
    }, async () => "testnet"),
    uri: paymentUri,
    encoder: encodeQr,
  };
}
