import { due, invoiceMemo, type Invoice } from "../core/invoice-source.ts";
import { amountZec, decimal } from "../core/zip321.ts";
import { button, controlIcon, disclosure, div, el, notice, p } from "./elements.ts";
import { orderReminder } from "./frame.ts";
import { renderQr, type Encoder } from "./qr.ts";

export type Route = "mobile" | "browser";
export type Notices = { invoice: string; review: string; receipt: string };
export type Actions = {
  walletName: string;
  supportContact?: string;
  detected: boolean;
  phone: boolean;
  notices?: Notices;
  container: HTMLElement;
  href: string;
  encoder: Encoder;
  check: () => void;
  canRequest: () => boolean;
  review: (route: Route) => void;
};

export function payoutText(invoice: Invoice) {
  return decimal(invoice.payoutAmount, invoice.payoutDecimals) + " tUSDT";
}

export function expiry(invoice: Invoice) {
  const date = new Date(invoice.expiresAt);
  const local = date.toLocaleString("en", { dateStyle: "medium", timeStyle: "medium" });
  const utc = date.toISOString().slice(0, 19).replace("T", " ");
  return `${local} local [${utc} UTC]`;
}

export function field(title: string, value: string, kind?: "code" | "payout") {
  return el("dl", kind === "payout" ? "split small payout" : "split small",
    el("dt", "", title), el("dd", "", el(kind === "code" ? "code" : "b", "", value)));
}

type CopyOptions = { shorten?: boolean; controls?: HTMLElement } & (
  | { kind: "memo" }
  | { kind: "amount" | "address" | "payment link"; canRequest: () => boolean }
);

export function copyField(title: string, value: string, options: CopyOptions) {
  const { kind, shorten, controls } = options;
  const canCopy = () => options.kind === "memo" || options.canRequest();
  const text = el("code", "copy-value", value);
  text.dir = "ltr";
  text.tabIndex = -1;
  // Keyboard and context-menu copies must not include a visual ellipsis.
  text.addEventListener("copy", event => {
    event.preventDefault();
    if (canCopy()) event.clipboardData?.setData("text/plain", value);
  });
  const feedback = div("copy-result small");
  feedback.setAttribute("role", "status");
  const toggle = shorten && button("Show all", () => show(text.textContent !== value), "quiet");
  function show(full: boolean) {
    if (!toggle) return;
    text.textContent = full ? value : value.slice(0, 12) + "…" + value.slice(-8);
    toggle.textContent = full ? "Show less" : "Show all";
    toggle.setAttribute("aria-label", toggle.textContent + " " + kind);
    toggle.setAttribute("aria-expanded", String(full));
  }
  if (shorten) show(false);
  const copy = button("Copy " + kind, async () => {
    if (!canCopy()) return;
    try {
      await navigator.clipboard.writeText(value);
      feedback.textContent = title + " copied.";
    } catch {
      if (!text.isConnected || !canCopy()) return;
      if (shorten) show(true);
      text.focus();
      const selection = window.getSelection();
      if (selection) {
        const range = document.createRange();
        range.selectNodeContents(text);
        selection.removeAllRanges();
        selection.addRange(range);
        feedback.textContent = "Text selected. Press Ctrl+C or Command+C to copy.";
      } else {
        feedback.textContent = "Clipboard unavailable. Select and copy the text below.";
      }
    }
  }, "quiet");
  controls?.append(copy);
  return el("dl", "copy-field small", el("dt", "split", el("b", "", title), ...(controls ? [] : [copy])),
    el("dd", "", feedback, div("split", text, ...(toggle ? [toggle] : []))));
}

function manual(invoice: Invoice, actions: Actions) {
  const { canRequest, href, detected, phone, review, walletName } = actions;
  const details = disclosure("Pay manually",
    p("Keep the memo exactly as it is. Without it we cannot match your payment.", "small"),
    copyField("Amount in ZEC", amountZec(due(invoice)), { kind: "amount", canRequest }),
    copyField("Address", invoice.address, { kind: "address", canRequest, shorten: true }),
    copyField("Memo", invoiceMemo(invoice.nonce), { kind: "memo" }),
    copyField("Payment link", href, { kind: "payment link", canRequest, shorten: true }));
  // Keep the other adapter reachable, including extensions installed after load.
  if (!detected) {
    details.append(button("Check for " + walletName, () => review("browser"), "quiet"));
  } else {
    details.append(payControl(phone ? "Pay with " + walletName : "Open in a wallet app",
      () => review(phone ? "browser" : "mobile"), false));
  }
  return details;
}

function payControl(label: string, action: () => void, primary = true) {
  const control = button(label, action, primary ? "primary" : "secondary");
  control.prepend(controlIcon("wallet"));
  control.setAttribute("aria-haspopup", "dialog");
  return div("row pay-control", control, el("span", "tag", "Testnet"));
}

export function checkout(invoice: Invoice, actions: Actions, ...intro: Node[]) {
  const { walletName, detected, phone, review, href, encoder, notices } = actions;
  const browser = detected && !phone;
  const scanFirst = !phone && !detected;
  const figure = el("figure", "qr");
  renderQr(href, encoder).then(svg => figure.append(svg)).catch(() => {
    figure.replaceWith(notice("QR code unavailable. Open your wallet or copy the payment link."));
  });
  const pay = payControl(browser ? "Pay with " + walletName : phone ? "Open in wallet" : "Open in a wallet app",
    () => review(browser ? "browser" : "mobile"));
  const scanTitle = "Scan with your Zcash wallet";
  return div("stack paying",
    el("h1", "", invoice.state === "UNDERPAID" ? "Amount still due" : scanFirst ? scanTitle : "Pay with Zcash"),
    ...intro,
    div("instructions", p("Switch your wallet to testnet."),
      p("Payments cannot be reversed. Pay the exact amount before the time ends.", "small"),
      ...(notices ? [p(notices.invoice, "small demo")] : [])),
    ...(scanFirst && invoice.state === "UNDERPAID" ? [el("h2", "separator", scanTitle)] : []),
    ...(scanFirst ? [figure, pay] : [pay]),
    ...(browser ? [el("h2", "separator", "Or scan with your phone"), figure] : []),
    div("folds",
      ...(phone ? [disclosure("Pay from another device", figure)] : []),
      manual(invoice, actions),
      disclosure("Payment details",
        field("What the shop receives", payoutText(invoice), "payout"),
        p("Mock token on BSC. The shop and payout amount are public.", "small"),
        p("Check that your wallet uses shielded funds. The facilitator sees the amount and memo.", "small"),
        p("Expires " + expiry(invoice), "small"))),
    div("check small", "Already paid? ", button("Check status", actions.check, "quiet")));
}

export function reviewDialog(
  invoice: Invoice, merchant: string, route: Route, notice: string | undefined,
  canRequest: () => boolean, proceed: (dialog: HTMLDialogElement) => void, cancel: () => void,
) {
  const title = el("h2", "", "Review payment");
  title.tabIndex = -1;
  title.autofocus = true;
  title.id = "review-title";
  const submit = button("Continue to wallet", () => {
    if (submit.ariaDisabled === "true") return;
    submit.ariaDisabled = "true";
    submit.textContent = "Checking invoice…";
    proceed(dialog);
  }, "primary");
  const controls = div("split small");
  const dialog = el("dialog", "", div("stack", title,
    div("split", el("b", "value", amountZec(due(invoice)) + " ZEC"), el("b", "", merchant)),
    p("Shielded Zcash", "small"),
    ...(route === "browser" ? [p("Connecting shares your wallet addresses with this page.", "small")] : []),
    copyField("Address", invoice.address, { kind: "address", canRequest, controls }),
    copyField("Memo", invoiceMemo(invoice.nonce), { kind: "memo", controls }),
    disclosure("Payment details", p("Invoice expires at " + expiry(invoice), "small"), controls),
    p("Nothing is sent until you confirm in your wallet.", "small"),
    ...(notice ? [p(notice, "small")] : []),
    p(orderReminder, "small"),
    div("controls row", button("Cancel", () => dialog.close()), div("row pay-control", submit, el("span", "tag", "Testnet")))));
  dialog.setAttribute("aria-labelledby", title.id);
  dialog.addEventListener("close", () => {
    if (!dialog.returnValue) cancel();
    dialog.remove();
  }, { once: true });
  return dialog;
}
