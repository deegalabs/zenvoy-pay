import { button, div, el, icon, label, openDialog, p, type Icon } from "./elements.ts";
import type { WalletError } from "../wallets/types.ts";

export type Issue = WalletError["reason"] | "LOADING" | "EMPTY" | "INVALID_MEMO" | "INVALID" | "OFFLINE" | "PENDING";

export function recoveryCopy(wallet: string) {
  return {
    LOADING: ["pending", "Loading invoice", "Retrieving your invoice",
      "Wait for the amount and expiration time. Wallet actions stay off until the invoice loads.", "Invoice guide"],
    EMPTY: ["empty", "Empty", "No invoice here",
      "This link has no payment request. Return to the merchant and open the report again.", "Merchant steps"],
    UNKNOWN: ["offline", "Error", "Unknown outcome",
      "A wallet response is missing. Check the original invoice and wallet history. Do not send again.", "Check invoice states"],
    DECLINED: ["refused", "Refused", "Wallet declined",
      "The wallet declined this request. Check your wallet history before opening the invoice again.", "View invoice"],
    MISSING_WALLET: ["wallet", "Missing wallet", wallet + " unavailable",
      "Scan the QR code with a shielded mobile wallet on testnet. Keep the memo unchanged.", "View QR code"],
    WRONG_NETWORK: ["network", "Wrong network", "Switch to testnet",
      `${wallet} is on mainnet. This testnet invoice is blocked. Switch to testnet in ${wallet} settings.`, "View wallet steps"],
    INVALID_MEMO: ["warning", "Invalid memo", "Memo too long",
      "The memo exceeds 512 bytes. Keep it intact and ask the merchant to correct the invoice before you send funds.", "Merchant steps"],
    NO_HANDLER: ["confirmed", "Wallet required", "No ZIP-321 handler",
      "Open the invoice on a computer. Scan the QR with a compatible shielded wallet.", "View desktop steps"],
    INVALID: ["warning", "Invoice error", "Invalid invoice",
      "Do not send to this invoice. Ask the merchant to correct the payment request.", "Merchant steps"],
    OFFLINE: ["offline", "Invoice error", "Cannot check invoice status",
      "Keep the original invoice. Check your wallet history before sending again.", "Check status"],
    PENDING: ["clock", "Await payment", "Check invoice status",
      "Check the original invoice and wallet history. Do not send again.", "Check status"],
  } satisfies Record<Issue, [Icon, string, string, string, string]>;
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

export function recovery(issue: Issue, wallet: string, resume: () => void, container: HTMLElement) {
  const [symbol, category, title, body, action] = recoveryCopy(wallet)[issue];
  function next() {
    switch (issue) {
      case "EMPTY":
      case "INVALID_MEMO":
      case "INVALID":
        openDialog(action, [p("Return to the merchant and open the report again."),
          p("Check the merchant, price, network and expiry.")], "Close", container);
        break;
      case "LOADING":
        openDialog(action, [p("Review the price and expiry before opening your wallet."),
          p("Wait for confirmation. Check access without paying again.")], "Close", container);
        break;
      case "WRONG_NETWORK":
      case "NO_HANDLER":
        const dialog = openDialog(action, [
          p(`Switch ${wallet} to testnet in its settings. This page cannot change the network for you.`),
          p("Use a shielded ZIP-321 wallet on testnet. Verify the address, amount and memo before confirming in your wallet."),
          button("View invoice", () => {
            dialog.close();
            resume();
          }),
        ], "Close", container);
        break;
      default: resume();
    }
  }
  return el("section", "panel stack recovery",
    div("split", el("span", "tile", icon(symbol, 24)), label(category)),
    el("h1", "", title), p(body), button(action, next));
}
