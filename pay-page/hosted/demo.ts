import { states, type InvoiceSource } from "../core/invoice-source.ts";
import type { CheckoutOptions, ZenvoyCheckout } from "../ui/checkout.ts";
import { recovery } from "../ui/recovery.ts";
import { encodeQr } from "../ui/qr.ts";
import { noirWallet } from "../wallets/noir.ts";
import { WalletError } from "../wallets/types.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";
import { FakeInvoiceSource, sampleAddress, sampleNonce } from "./fake-source.ts";

const exceptions = ["DECLINED", "UNKNOWN", "MISSING_WALLET", "WRONG_NETWORK", "NO_HANDLER"] as const;

const scenes = [...states, "LOADING", "OFFLINE", "EMPTY", "INVALID_MEMO", ...exceptions];
const wallets = ["testnet", "missing", "mainnet", "declined", "unknown", "no-handler"];

export function startDemo(checkout: ZenvoyCheckout, params: URLSearchParams) {
  const initialIssue = exceptions.find(value => value === params.get("state"));
  const options = demoOptions(params);
  const start = () => checkout.start(options);
  if (!initialIssue) return start();
  const card = recovery(initialIssue, options.walletName, () => {
    card.querySelector("p")!.textContent = "Demo status unchanged. Check your wallet history. Do not send again.";
  }, start);
  checkout.replaceChildren(card);
}

export function demoOptions(params: URLSearchParams): CheckoutOptions {
  const wallet = params.get("wallet") ?? "testnet";
  const scene = wallets.includes(wallet)
    ? scenes.find(name => name === (params.get("state") ?? "CREATED"))
    : undefined;
  const state = states.find(value => value === scene);
  const fake = new FakeInvoiceSource(state);
  const source: InvoiceSource = {
    async get(nonce) {
      if (scene === "LOADING") return new Promise(() => {});
      if (scene === "OFFLINE") throw new Error("Demo offline");
      if (!scene || scene === "EMPTY") return null;
      const invoice = await fake.get(nonce);
      if (invoice && scene === "INVALID_MEMO") return { ...invoice, memo: "x".repeat(513) };
      return invoice;
    },
  };

  // A handoff only advances the fake source. No wallet extension or URI handler is invoked.
  return {
    notices: {
      invoice: "Demo · Sample invoice · Do not pay this QR code.",
      review: "Fictional address · No funds move in this preview.",
      receipt: "Sample payout · No transaction was broadcast.",
    },
    nonce: sampleNonce,
    source, walletName: "NoirWallet", detected: wallet !== "missing",
    browser: noirWallet(wallet === "missing" ? undefined : {
      async request({ method }) {
        if (method === "zcash_requestAccounts") {
          if (wallet === "declined") throw new Error("Connection declined");
          return { transparent: "", shielded: wallet === "mainnet" ? "u1mainnet" : sampleAddress, accounts: [] };
        }
        if (wallet === "unknown") throw new Error("Wallet locked");
        fake.simulatePayment();
        return "demo";
      },
    }),
    mobile: zip321Wallet(() => {
      if (wallet === "no-handler") throw new WalletError("NO_HANDLER");
      if (wallet === "declined") throw new WalletError("DECLINED");
      if (wallet === "unknown") throw new WalletError("UNKNOWN");
      fake.simulatePayment();
    }, async () => "testnet"),
    uri: paymentUri,
    encoder: encodeQr,
  };
}
