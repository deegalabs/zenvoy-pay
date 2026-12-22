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
  review: (route: Route) => void;
};

export const expiry = (invoice: Invoice) =>
  new Date(invoice.expiresAt).toISOString().slice(11, 16) + " UTC";

export const total = (invoice: Invoice) => amountZec(invoice.amountZatoshis) + " ZEC";

export function merchant(invoice: Invoice) {
  return div("row merchant", el("span", "tile", icon("file", 24)),
    div("", el("b", "", invoice.resource), div("small muted", invoice.merchant)));
}

export function field(title: string, value: string, code = false) {
  return div("split small field", el("span", "", title), el(code ? "code" : "b", "", value));
}

function recipient(invoice: Invoice, review = false) {
  const address = el("bdi", "address", invoice.address);
  address.dir = "ltr";
  return div("stack compact recipient",
    el("b", "", review ? "Payee · Facilitator for " + invoice.merchant : "Facilitator address · Testnet"),
    address, field(review ? "Invoice memo" : "Memo", invoice.memo, true));
}

export function disclosure(invoice: Invoice) {
  return p(`Your address, amount and memo are shielded on Zcash. The facilitator sees each payment. The merchant and payout amount are public on ${invoice.payout.chain}.`, "small muted");
}

function quote(invoice: Invoice) {
  const { payout } = invoice;
  return el("aside", "receipt stack quote",
    div("desktop", merchant(invoice)), div("desktop rule"),
    div("row pay-label", div("desktop coin", icon("zec", 24)),
      div("", label("You pay"), el("b", "desktop", "Shielded Zcash · Testnet")),
      el("span", "mobile accent", icon("coin", 24))),
    div("payamount", amountZec(invoice.amountZatoshis), el("small", "", " ZEC")),
    div("mobile small muted", "Shielded Zcash · Test coins"),
    recipient(invoice), div("tear"),
    div("desktop stack", label("Merchant receives"), el("b", "value", payout.amount),
      p(`${payout.assetLabel} · ${payout.chain} testnet`, "muted")),
    div("desktop", p(`The merchant and payout amount are public on ${payout.chain}.`)),
    div("mobile stack compact", field("Merchant receives", payout.amount),
      div("split small muted", payout.chain + " testnet", el("span", "", payout.assetLabel))),
    div("desktop push", notice("After broadcast you cannot recall this payment. Late or incomplete sends may be lost.")));
}

export function checkButton(text: string, check: () => void) {
  const control = button(text, check);
  control.prepend(icon("refresh", 20));
  return control;
}

export function payControl(control: HTMLElement) {
  control.setAttribute("aria-haspopup", "dialog");
  return div("row pay-control", control, tag("Testnet", "network"));
}

export function mobileButton(title: string, actions: Actions) {
  return button(title, () => actions.review("mobile"), "btn primary");
}

function options(invoice: Invoice, actions: Actions) {
  const { walletName, check, review } = actions;
  const open = mobileButton("Open in wallet", actions);
  const figure = el("figure", "qr");
  renderQr(actions.href, actions.encoder).then(svg => figure.append(svg)).catch(() => {
    figure.replaceWith(notice("QR code unavailable. Use the wallet link on your phone."));
  });
  const help = button("Wallet help", () => walletHelp(walletName, actions.container), "link");
  help.append(icon("right"));
  const network = el("p", "", `Switch ${walletName} to `, el("b", "", "testnet"),
    " in its settings. This page cannot change the network for you.");
  return div("stack options",
    div("mobile stack mobile-payment",
      div("row small", icon("clock"), el("b", "", "Expires at " + expiry(invoice))),
      p("Keep the memo. Sent funds cannot be recalled. Late payments may be lost.", "small"),
      p("Switch your wallet to testnet. Test coins only.", "small"),
      payControl(open),
      div("feedback center"),
      p("ZIP-321 fills in the details. Confirm or cancel in your wallet.", "small muted center")),
    el("section", "desktop panel row scan", figure, div("stack",
      label("Option 01   /   Mobile wallet", "accent"),
      el("h2", "", "Scan with your phone"),
      p("Use a shielded ZIP-321 wallet on testnet. Verify the address, amount and memo before confirming in your wallet."),
      div("row small muted", icon("qr"), "Testnet QR"))),
    el("section", "desktop panel stack browser",
      div("split", label("Option 02   /   Browser wallet", "accent"),
        actions.detected ? tag("Detected", "check") : tag("Unavailable", "refused")),
      el("h2", "", "Review in " + walletName), network,
      p("Review the address, amount and memo. Confirm or cancel in your wallet.", "small"),
      div("feedback"),
      div("row", payControl(button("Pay with " + walletName, () => review("browser"), "btn primary")), help)),
    div("split check", "Already sent your payment?", checkButton("Check invoice status", check)),
    div("mobile center", button("Wallet help", () => walletHelp(walletName, actions.container), "link")));
}

export function checkout(invoice: Invoice, actions: Actions) {
  const title = el("h1", "", el("span", "desktop", "Pay for the "), el("span", "resource", invoice.resource));
  return div("checkout",
    div("split top",
      div("row merchant", el("span", "mobile tile", icon("file", 24)), div("", title,
        p(invoice.merchant + " · Testnet only", "desktop"),
        div("mobile small muted", invoice.merchant),
        ...(actions.notices ? [p(actions.notices.invoice, "small muted")] : []))),
      tag("Expires at " + expiry(invoice), "clock", "desktop current")),
    div("layout", quote(invoice), options(invoice, actions)),
    el("footer", "stack rule",
      div("desktop split", div("row", el("span", "tile lit", icon("code", 24)),
        div("", el("b", "", actions.walletName + " handoff"), p("Shielded only · Memo up to 512 bytes", "small muted"))),
        el("code", "snippet", "zcash.", el("span", "accent", "sendTransaction"), "({to, amount, memo})")),
      disclosure(invoice),
      div("split small", div("", el("b", "", "Invoice ready"), p("Review the price and expiry before opening your wallet.")),
        label("Created · Await payment"))));
}

export function reviewDialog(invoice: Invoice, name: string, notice: string | undefined, proceed: () => void, cancel: () => void) {
  const balance = invoice.state === "UNDERPAID";
  const amount = amountZec(due(invoice)) + " ZEC";
  const title = el("h2", "", "Review before opening your wallet");
  title.tabIndex = -1;
  title.autofocus = true;
  title.id = "review-title";
  const cancelButton = button("Cancel", () => dialog.close());
  const submit = button("Continue to wallet", () => {
    dialog.close("continue");
    proceed();
  }, "btn light");
  const detail = div("stack",
    div("", div("value", amount), p("Shielded Zcash · Testnet · Test coins")),
    div("stack compact", recipient(invoice, true),
      p(`Merchant payout · ${invoice.payout.amount} on ${invoice.payout.chain} testnet`, "small muted"),
      p("Invoice expires at " + expiry(invoice), "small")),
    p("Your wallet will show the payment and ask for confirmation. Nothing is sent until you confirm in your wallet."),
    p(balance ? "Check that only the remaining balance is due. Cancel if a payment is pending."
      : "Check the address, amount and memo. You cannot recall the payment after broadcast.", "small"),
    ...(notice ? [p(notice, "small muted")] : []));
  detail.id = "review-details";
  const dialog = el("dialog", "review", div("stack",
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
