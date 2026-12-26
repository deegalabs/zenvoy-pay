import type { WalletError } from "../wallets/types.ts";
import { button, contact, div, el, p } from "./elements.ts";
import { skeleton } from "./frame.ts";

export type Issue = WalletError["reason"] | "REGRESSED" | "CHANGED" | "LOADING" | "EMPTY" | "INVALID_MEMO" | "INVALID" | "OFFLINE" | "PENDING" | "OPENED";

const adviceCopy = {
  "other-browser": "This browser cannot save the payment state, so open the shop's link in another browser only if you have never sent anything for this invoice.",
  "new-invoice": "If you have never sent anything for this invoice, ask the shop for a new invoice and do not pay this one again.",
};
export type Advice = keyof typeof adviceCopy | "none";

export function updateAdvice(card: HTMLElement, advice: Advice) {
  const current = card.querySelector(".advice");
  const classes = "advice " + advice;
  if (current?.className === classes) return;
  current?.remove();
  if (advice === "none") return;
  // A stopped card has no buttons, just the contact line at the end.
  card.insertBefore(p(adviceCopy[advice], classes), card.querySelector("button") ?? card.lastElementChild);
}

function recoveryCopy(wallet: string) {
  return {
    REGRESSED: ["Payment status moved backwards",
      "Do not send again. Check your wallet history.", ""],
    CHANGED: ["This invoice changed",
      "We cannot verify the new terms. Do not use the old QR code or payment link. Check your wallet history.", ""],
    EMPTY: ["Invoice not found",
      "If you paid, check your wallet history. Otherwise, ask the shop for a new link.", "check"],
    UNKNOWN: ["Unknown outcome",
      "This page cannot confirm your payment. Do not send again. Reject any open request in your wallet, even after the deadline. Check your wallet history.", "check"],
    DECLINED: ["Wallet connection failed",
      "Check your wallet history before trying again.", "back"],
    MISSING_WALLET: [wallet + " unavailable",
      "No payment was sent. Go back and scan the QR code or open a wallet app.", "back"],
    WRONG_NETWORK: ["Switch to testnet",
      "No payment was sent. Switch your wallet to Zcash testnet before trying again.", "back"],
    INVALID_MEMO: ["Memo too long",
      "Do not send funds or edit the memo. Ask the shop to correct the invoice.", "check"],
    NO_HANDLER: ["Wallet did not open",
      "No payment was sent. Go back and scan the QR code or pay manually.", "back"],
    INVALID: ["Invalid invoice",
      "Do not pay this invoice. If you already paid, check your wallet history. Ask the shop to verify the details.", "check"],
    OFFLINE: ["Cannot check invoice status",
      "This page will try again. If you paid, check your wallet history. Do not send again.", "check"],
    PENDING: ["Waiting for payment",
      "Check your wallet for a request. Do not pay twice.", "check"],
    OPENED: ["Check your wallet",
      "If you confirmed, wait here. Do not pay again. If you cancelled or the app did not open, check your wallet history before going back.", "check"],
  } satisfies Record<Exclude<Issue, "LOADING">, [string, string, "" | "check" | "back"]>;
}

export function recovery(issue: Issue, wallet: string, check: () => void, resume: () => void,
  stopped = false, email?: string) {
  if (issue === "LOADING") return div("stack", el("h1", "", "Retrieving your invoice"), skeleton());
  const [title, body, action] = recoveryCopy(wallet)[issue];
  const card = div("stack recovery", el("h1", "", title), p(body));
  if (!stopped && action === "back") card.append(button("Back to invoice", resume));
  if (!stopped && action === "check") card.append(button("Check status", check));
  if (issue === "OPENED" && !stopped) card.append(button("I did not send. Back to invoice", resume, "quiet"));
  card.append(contact(email));
  return card;
}

export function walletHelp(container: HTMLElement) {
  const heading = el("h2", "", "Wallet help");
  heading.id = "help-title";
  heading.tabIndex = -1;
  heading.autofocus = true;
  const dialog = el("dialog", "", div("stack", heading,
    p("Check your wallet history for the Zcash payment. Keep the memo if you need help from the shop. Do not pay again."),
    button("Close", () => dialog.close())));
  dialog.setAttribute("aria-labelledby", heading.id);
  dialog.addEventListener("close", () => dialog.remove(), { once: true });
  container.append(dialog);
  dialog.showModal();
}
