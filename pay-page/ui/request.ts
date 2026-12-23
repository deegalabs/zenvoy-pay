import { due, type Invoice } from "../core/invoice-source.ts";
import { amountZec } from "../core/zip321.ts";
import { button, div, el, icon, label, notice, p, tag } from "./elements.ts";
import { renderQr, type Encoder } from "./qr.ts";
import { walletHelp } from "./recovery.ts";

export type Route = "mobile" | "browser";
export type Notices = { invoice: string; review: string; receipt: string };
export type Actions = {
  walletName: string;
  detected: boolean;
  notices?: Notices;
  container: HTMLElement;
  href: string;
  encoder: Encoder;
  check: () => void;
  canRequest: () => boolean;
  review: (route: Route) => void;
};

export function expiry(invoice: Invoice) {
  const date = new Date(invoice.expiresAt);
  const local = date.toLocaleString("en", { dateStyle: "medium", timeStyle: "medium" });
  const utc = date.toISOString().slice(0, 19).replace("T", " ");
  return `${local} local [${utc} UTC]`;
}

export const total = (invoice: Invoice) => amountZec(invoice.amountZatoshis) + " ZEC";

export function merchant(invoice: Invoice) {
  return div("row merchant", el("span", "tile", icon("file", 24)),
    div("", el("b", "", invoice.resource), div("small muted", invoice.merchant)));
}

export function field(title: string, value: string, code = false) {
  return el("dl", "split small field", el("dt", "", title), el("dd", "", el(code ? "code" : "b", "", value)));
}

type RequestField = "address" | "payment link";

export function copyField(title: string, value: string, kind: "memo"): HTMLDListElement;
export function copyField(title: string, value: string, kind: RequestField, canRequest: () => boolean): HTMLDListElement;
export function copyField(title: string, value: string, kind: "memo" | RequestField, canRequest?: () => boolean) {
  const canCopy = () => kind === "memo" || canRequest?.();
  const text = el(kind === "address" ? "bdi" : "code", "copy-value", value);
  text.dir = "ltr";
  text.tabIndex = -1;
  const feedback = div("copy-result small");
  feedback.setAttribute("role", "status");
  const copy = button("Copy " + kind, async () => {
    if (!canCopy()) return;
    try {
      await navigator.clipboard.writeText(value);
      feedback.textContent = title + " copied.";
    } catch {
      // Local HTTP and some browsers deny clipboard access. Leave the exact
      // text selected for the platform copy shortcut, including inside dialogs.
      if (!text.isConnected || !canCopy()) return;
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
  }, "link small");
  return el("dl", "copy-field", el("dt", "split small", el("b", "", title), copy),
    el("dd", "", feedback, text));
}

export function recipient(invoice: Invoice, canRequest: () => boolean, review = false) {
  return div("stack compact recipient",
    copyField(review ? "Facilitator for " + invoice.merchant : "Address from invoice", invoice.address, "address", canRequest),
    copyField("Memo", invoice.memo, "memo"));
}

export function disclosure(invoice: Invoice) {
  return p(`Your address, amount and memo are shielded on Zcash. The facilitator sees each payment. The merchant and payout amount are public on ${invoice.payout.chain} testnet.`, "small muted");
}

function quote(invoice: Invoice, canRequest: () => boolean) {
  const { payout } = invoice;
  return el("aside", "receipt stack quote",
    div("desktop", merchant(invoice)), div("desktop rule"),
    div("row pay-label", div("desktop coin", icon("zec", 24)),
      div("", label("You pay"), el("b", "desktop", "Shielded Zcash · Testnet")),
      el("span", "mobile accent", icon("coin", 24))),
    div("payamount", amountZec(invoice.amountZatoshis), el("small", "", " ZEC")),
    div("mobile small muted", "Shielded Zcash · Test coins"),
    recipient(invoice, canRequest), div("tear"),
    div("desktop stack", label("Merchant receives"), el("b", "value", payout.amount),
      p(`${payout.assetLabel} · ${payout.chain} testnet`, "muted")),
    div("desktop", p(`The merchant and payout amount are public on ${payout.chain} testnet.`)),
    div("mobile stack compact", field("Merchant receives", payout.amount),
      div("split small muted", payout.chain + " testnet", el("span", "", payout.assetLabel))),
    div("desktop push", notice("After broadcast you cannot recall this payment. Late or incomplete sends may be lost.")));
}

export function checkButton(text: string, check: () => void) {
  const control = button(text, check);
  control.prepend(icon("refresh", 20));
  return control;
}

function payControl(control: HTMLElement) {
  control.setAttribute("aria-haspopup", "dialog");
  return div("row pay-control", control, tag("Testnet", "network"));
}

export function walletOptions(actions: Actions) {
  const { walletName, detected, check, review, href, encoder } = actions;
  const figure = el("figure", "qr");
  renderQr(href, encoder).then(svg => figure.append(svg)).catch(() => {
    figure.replaceWith(notice("QR code unavailable. Copy the payment link or open your wallet."));
  });
  const help = button("Wallet help", () => walletHelp(walletName, actions.container), "link");
  help.append(icon("right"));
  return div("stack options",
    el("section", "panel stack",
      div("row scan", figure, div("stack",
        label("Option 01   /   ZIP-321", "accent"),
        el("h2", "", "Open or scan"),
        p("Switch your wallet to testnet. Check the address, amount and memo before confirming in your wallet."),
        payControl(button("Open in wallet", () => review("mobile"), "btn primary")))),
      copyField("ZIP-321 payment link", href, "payment link", actions.canRequest)),
    el("section", "panel stack browser",
      div("split", label("Option 02   /   Browser wallet", "accent"),
        detected ? tag("Detected", "check") : tag("Unavailable", "refused")),
      el("h2", "", detected ? "Review in " + walletName : walletName + " not found"),
      detected ? p(`Switch ${walletName} to testnet in its settings. Confirm or cancel in your wallet.`)
        : p("Scan the QR code or open the payment link with a testnet wallet."),
      div("row", detected
        ? payControl(button("Pay with " + walletName, () => review("browser"), "btn primary"))
        : button("Check for " + walletName, () => review("browser")), help)),
    div("feedback"),
    div("split check", "Already sent your payment?", checkButton("Check status", check)));
}

export function checkout(invoice: Invoice, actions: Actions) {
  const title = el("h1", "", el("span", "desktop", "Pay for the "), el("span", "resource", invoice.resource));
  return div("checkout",
    div("split top",
      div("row merchant", el("span", "mobile tile", icon("file", 24)), div("", title,
        p(invoice.merchant + " · Testnet only", "desktop"),
        div("mobile small muted", invoice.merchant),
        ...(actions.notices ? [p(actions.notices.invoice, "small muted")] : []))),
      div("row small accent", icon("clock"), el("span", "", "Expires " + expiry(invoice)))),
    div("layout", quote(invoice, actions.canRequest), div("stack",
      p("Keep the memo. Sent funds cannot be recalled. Late payments may be lost.", "mobile small"),
      walletOptions(actions))),
    el("footer", "stack rule", disclosure(invoice)));
}

export function reviewDialog(
  invoice: Invoice, route: Route, walletName: string, notice: string | undefined,
  canRequest: () => boolean, proceed: (dialog: HTMLDialogElement) => void, cancel: () => void,
) {
  const name = route === "mobile" ? "Mobile wallet" : walletName + " review";
  const balance = invoice.state === "UNDERPAID";
  const amount = amountZec(due(invoice)) + " ZEC";
  const title = el("h2", "", "Review before opening your wallet");
  title.tabIndex = -1;
  title.autofocus = true;
  title.id = "review-title";
  const cancelButton = button("Cancel", () => dialog.close());
  const submit = button("Continue to wallet", () => {
    if (submit.ariaDisabled === "true") return;
    submit.ariaDisabled = "true";
    submit.textContent = "Checking invoice…";
    proceed(dialog);
  }, "btn light");
  const detail = div("stack",
    div("", div("value", amount), p("Shielded Zcash · Testnet · Test coins")),
    ...(route === "browser" ? [p("Funding source · Shielded", "small"),
      p("Connecting shares your wallet addresses with this page.", "small")] : []),
    div("stack compact", recipient(invoice, canRequest, true),
      p(`Merchant payout · ${invoice.payout.amount} on ${invoice.payout.chain} testnet`, "small muted"),
      p("Invoice expires at " + expiry(invoice), "small")),
    p("Your wallet will show the payment and ask for confirmation. Nothing is sent until you confirm in your wallet."),
    p(balance ? "Check that only the remaining balance is due. Cancel if a payment is pending."
      : "Check the address, amount and memo. You cannot recall the payment after broadcast.", "small"),
    ...(notice ? [p(notice, "small muted")] : []));
  detail.id = "review-details";
  const dialog = el("dialog", "", div("stack",
    div("split", tag("Testnet", "network"), label(balance ? "Remaining balance" : name)), title, detail,
    div("row controls", cancelButton, div("row pay-control", submit, tag("Testnet", "network")))));
  dialog.setAttribute("aria-labelledby", title.id);
  dialog.setAttribute("aria-describedby", detail.id);
  dialog.addEventListener("close", () => {
    if (!dialog.returnValue) cancel();
    dialog.remove();
  }, { once: true });
  return dialog;
}
