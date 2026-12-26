import { MemoTooLong, states, validateInvoice, type InvoiceSource } from "../core/invoice-source.ts";
import type { CheckoutOptions, ZenvoyCheckout } from "../ui/checkout.ts";
import { frame } from "../ui/frame.ts";
import { invoiceKeys } from "../ui/pending.ts";
import { recovery, updateAdvice } from "../ui/recovery.ts";
import { encodeQr } from "../ui/qr.ts";
import { noirWallet, paymentUri, zip321Wallet } from "../wallets/index.ts";
import { WalletError } from "../wallets/types.ts";
import { FakeInvoiceSource, sampleAddress, sampleNonce } from "./fake-source.ts";

const exceptions = ["DECLINED", "UNKNOWN", "MISSING_WALLET", "WRONG_NETWORK", "NO_HANDLER", "PENDING", "OPENED", "CHANGED", "REGRESSED"] as const;

const scenes = [...states, "LOADING", "OFFLINE", "EMPTY", "CLOSED", "INVALID", "INVALID_MEMO", ...exceptions];
const wallets = ["testnet", "missing", "mainnet", "declined", "unknown", "no-handler"];

export async function startDemo(checkout: ZenvoyCheckout, params: URLSearchParams) {
  // Each load creates a new sample invoice with the same nonce.
  try {
    const keys = await invoiceKeys(sampleNonce);
    window.localStorage.removeItem(keys.marker);
    window.localStorage.removeItem(keys.progress);
  } catch {
    // Leave the checkout's storage safeguards in place.
  }
  const initialIssue = exceptions.find(value => value === params.get("state"));
  const options = demoOptions(params);
  const start = () => checkout.start(options);
  if (!initialIssue) return start();
  const invoice = await options.source.get(options.nonce);
  if (!invoice) return start();
  validateInvoice(invoice, options.nonce);
  const card = recovery(initialIssue, options.walletName, () => {
    const feedback = checkout.querySelector(".feedback")!;
    feedback.setAttribute("role", "status");
    feedback.textContent = "Demo status unchanged.";
  }, start, false, options.merchant.supportContact);
  if (initialIssue === "UNKNOWN") updateAdvice(card, "new-invoice");
  checkout.replaceChildren(frame(card, options.merchant.name, invoice));
  document.title = "Demo · " + card.querySelector("h1")!.textContent + " · ZenvoyPay";
}

export function demoOptions(params: URLSearchParams): CheckoutOptions {
  const wallet = params.get("wallet") ?? "testnet";
  const scene = wallets.includes(wallet)
    ? scenes.find(name => name === (params.get("state") ?? "CREATED"))
    : undefined;
  const state = states.find(value => value === scene);
  const fake = new FakeInvoiceSource(state);
  if (scene === "CLOSED") fake.expiresAt = Date.now() - 1;
  const source: InvoiceSource = {
    async get(nonce) {
      if (scene === "LOADING") return new Promise(() => {});
      if (scene === "OFFLINE") throw new Error("Demo offline");
      if (!scene || scene === "EMPTY") return null;
      const invoice = await fake.get(nonce);
      if (invoice && scene === "INVALID") return { ...invoice, address: "" };
      if (invoice && scene === "INVALID_MEMO") throw new MemoTooLong();
      return invoice;
    },
  };

  // A handoff only advances the fake source. No wallet extension or URI handler is invoked.
  return {
    notices: {
      invoice: "Sample invoice. Do not pay this QR code.",
      review: "Fictional address · No funds move in this preview.",
      receipt: "Sample payout · No transaction was broadcast.",
    },
    nonce: sampleNonce, merchant: { name: "api.example.com", supportContact: "support@example.com" },
    source, walletName: "NoirWallet", detected: wallet !== "missing" && wallet !== "no-handler",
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
    }, async () => wallet === "mainnet" ? "mainnet" : "testnet"),
    uri: paymentUri,
    encoder: encodeQr,
  };
}
