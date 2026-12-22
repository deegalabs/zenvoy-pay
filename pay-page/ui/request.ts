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

export function mobileLink(title: string, actions: Actions) {
  const link = el("a", "btn primary", title);
  link.href = actions.href;
  link.addEventListener("click", event => {
    event.preventDefault();
    actions.review("mobile");
  });
  return link;
}

function options(invoice: Invoice, actions: Actions) {
  const { walletName, check, review } = actions;
  const link = mobileLink("Open in wallet", actions);
  const figure = el("figure", "qr");
  renderQr(link, actions.encoder).then(svg => figure.append(svg)).catch(() => {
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
      payControl(link),
      div("feedback center"),
      p(`ZIP-321 fills the details. Choose Cancel or Confirm send of ${total(invoice)} in your wallet.`, "small muted center")),
    el("section", "desktop panel row scan", figure, div("stack",
      label("Option 01   /   Mobile wallet", "accent"),
      el("h2", "", "Scan with your phone"),
      p("Use a shielded ZIP-321 wallet on testnet. Verify the address, amount and memo before confirming in your wallet."),
      div("row small muted", icon("qr"), "Testnet QR"))),
    el("section", "desktop panel stack browser",
      div("split", label("Option 02   /   Browser wallet", "accent"),
        actions.detected ? tag("Detected", "check") : tag("Unavailable", "refused")),
      el("h2", "", "Review in " + walletName), network,
      p(`Opening the wallet sends nothing. Review the full payee, then choose Cancel or Confirm send of ${total(invoice)}.`, "small"),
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

export function reviewDialog(invoice: Invoice, name: string, notice: string | undefined, confirm: () => void, cancel: () => void) {
  const balance = invoice.state === "UNDERPAID";
  const amount = amountZec(due(invoice)) + " ZEC";
  const title = el("h2", "", balance ? "Confirm remaining balance?" : "Confirm payment?");
  title.tabIndex = -1;
  title.autofocus = true;
  title.id = "review-title";
  const cancelButton = button("Cancel", () => dialog.close());
  const submit = button("Confirm send of " + amount, () => {
    dialog.close("confirmed");
    confirm();
  }, "btn light");
  const detail = div("stack",
    div("", div("value", amount), p("Shielded Zcash · Testnet · Test coins")),
    div("stack compact", recipient(invoice, true),
      p(`Merchant payout · ${invoice.payout.amount} on ${invoice.payout.chain} testnet`, "small muted"),
      p("Invoice expires at " + expiry(invoice), "small")),
    p(balance ? "Cancel if the invoice has expired or a send is pending. This sends only the balance. It cannot be recalled after broadcast."
      : `This sends shielded ZEC to the facilitator for this invoice. The ${invoice.payout.chain} payout is separate. You cannot recall the payment after broadcast.`),
    ...(notice ? [p(notice, "small muted")] : []));
  detail.id = "review-details";
  const dialog = el("dialog", "review", div("stack",
    div("split", tag("Testnet", "network"), label(balance ? "Remaining balance" : name)), title, detail,
    div("row controls", cancelButton, div("row pay-control", submit, tag("Testnet", "network")))));
  dialog.setAttribute("role", "alertdialog");
  dialog.setAttribute("aria-labelledby", title.id);
  dialog.setAttribute("aria-describedby", detail.id);
  dialog.addEventListener("close", () => {
    if (!dialog.returnValue) cancel();
    dialog.remove();
  }, { once: true });
  return dialog;
}
