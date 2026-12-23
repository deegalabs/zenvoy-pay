import { button, div, el, icon, label, openDialog, p, type Icon } from "./elements.ts";
import type { WalletError } from "../wallets/types.ts";

export type Issue = WalletError["reason"] | "REGRESSED" | "CHANGED" | "LOADING" | "EMPTY" | "INVALID_MEMO" | "INVALID" | "OFFLINE" | "PENDING" | "OPENED";

function recoveryCopy(wallet: string) {
  return {
    REGRESSED: ["warning", "Payment stopped", "Payment status moved backwards",
      "We already saw a payment. Do not send again. Check your wallet history and contact the merchant.", ""],
    CHANGED: ["warning", "Payment stopped", "This invoice changed",
      "Do not use the previous QR code or payment link. Contact the merchant to verify the details.", ""],
    LOADING: ["pending", "Loading invoice", "Retrieving your invoice",
      "Wait for the amount and expiration time. Wallet actions stay off until the invoice loads.", ""],
    EMPTY: ["empty", "Empty", "No invoice here",
      "This link has no payment request. Return to the merchant and open the report again.", "check"],
    UNKNOWN: ["offline", "Error", "Unknown outcome",
      "This page cannot confirm your payment. You can still approve an open request in your wallet after this page's deadline, so reject it there. Check the original invoice and wallet history. Do not send again.", "check"],
    DECLINED: ["refused", "Refused", "Wallet declined",
      "The wallet declined this request. Check your wallet history before opening the invoice again.", "back"],
    MISSING_WALLET: ["wallet", "Missing wallet", wallet + " unavailable",
      "Scan the QR code with a shielded mobile wallet on testnet. Keep the memo unchanged.", "back"],
    WRONG_NETWORK: ["network", "Wrong network", "Switch to testnet",
      `Your wallet must confirm the Zcash testnet network before payment. Check its network settings.`, "back"],
    INVALID_MEMO: ["warning", "Invalid memo", "Memo too long",
      "The memo exceeds 512 bytes. Keep it intact and ask the merchant to correct the invoice before you send funds.", "check"],
    NO_HANDLER: ["wallet", "Wallet required", "Wallet did not open",
      "Return to the invoice to scan the QR code or choose a browser wallet on testnet.", "back"],
    INVALID: ["warning", "Invoice error", "Invalid invoice",
      "Do not send to this invoice. Ask the merchant to correct the payment request.", "check"],
    OFFLINE: ["offline", "Invoice error", "Cannot check invoice status",
      "Keep the original invoice. Check your wallet history before sending again.", "check"],
    PENDING: ["clock", "Wallet", "Waiting for payment",
      "Check your wallet for a confirmation request or a pending payment. Do not pay twice.", "check"],
    OPENED: ["wallet", "Wallet", "Check your wallet",
      "If you confirmed, wait for the invoice to update. If the wallet did not open or you cancelled, check your wallet history before returning.", "check"],
  } satisfies Record<Issue, [Icon, string, string, string, "" | "check" | "back"]>;
}

export function walletHelp(wallet: string, container: HTMLElement) {
  const messages = recoveryCopy(wallet);
  openDialog("Wallet help", [
    p("If status is uncertain, reconcile the original invoice first."),
    ...(["WRONG_NETWORK", "MISSING_WALLET", "NO_HANDLER", "DECLINED", "UNKNOWN"] as const).map(key => {
      const [symbol, , title, body] = messages[key];
      return div("stack compact rule", el("h3", "row", icon(symbol, 20), title), p(body, "small"));
    }),
  ], "Close", container);
}

export function recovery(issue: Issue, wallet: string, check: () => void, resume: () => void, stopped = false) {
  const [symbol, category, title, body, action] = recoveryCopy(wallet)[issue];
  const card = el("section", "panel stack recovery",
    div("split", el("span", "tile", icon(symbol, 24)), label(category)),
    el("h1", "", title), p(body));
  if (stopped) return card;
  if (action === "back") card.append(button("Back to invoice", resume));
  if (action === "check") card.append(button("Check status", check));
  if (issue === "OPENED") card.append(button("I did not send. Back to invoice", resume));
  return card;
}
