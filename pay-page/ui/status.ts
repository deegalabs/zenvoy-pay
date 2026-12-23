import { due, payoutExplorer, type Invoice, type ReviewReason } from "../core/invoice-source.ts";
import { amountZec } from "../core/zip321.ts";
import { button, div, el, icon, label, notice, openDialog, p, tag } from "./elements.ts";
import { walletHelp } from "./recovery.ts";
import {
  checkButton, checkout, copyField, disclosure, expiry, field, merchant, recipient, total, walletOptions, type Actions,
} from "./request.ts";

const explanation = "Your wallet shows the Zcash payment you made. This shows the payout it caused. The published viewing key does not open payments made here.";

function settled(invoice: Invoice & { state: "SETTLED" }, { notices, container }: Actions) {
  const { payout } = invoice;
  const url = payoutExplorer(invoice);
  const explorer = url && el("a", "link", "View payout on " + payout.chain + " testnet", icon("external"),
    el("bdi", "small", url.host));
  if (explorer && url) {
    explorer.href = url.href;
    explorer.referrerPolicy = "no-referrer";
  }
  function showReceipt() {
    openDialog(invoice.resource, [
      p(invoice.merchant + " · Merchant paid"),
      field("Shielded Zcash", total(invoice)), field(payout.chain + " testnet", payout.amount),
      copyField("Memo", invoice.memo, "memo"),
      p("Keep the original invoice to check delivery with the merchant.", "small"),
      ...(notices ? [p(notices.receipt, "small muted")] : []),
    ], "Close receipt", container);
  }
  function access() {
    openDialog("How to access the report", [
      p("Return to the merchant page to access the report. Your payment is already recorded."),
    ], "Close", container);
  }
  return div("status stack",
    div("stack center success", div("seal", icon("check", 40)), el("h1", "", "Merchant paid"),
      p("Check access with the merchant.", "small")),
    div("receipt stack", merchant(invoice), div("tear"),
      copyField("Memo", invoice.memo, "memo"), field("Paid on Zcash", total(invoice)),
      field("Merchant received on " + payout.chain + " testnet", payout.amount), div("row", icon("settled"), label("Payout complete"))),
    p("Keep your receipt with both records."),
    p(`The receipt shows both amounts. The merchant and payout amount are public on ${payout.chain} testnet.`, "small muted"),
    div("stack panel evidence",
      field("Nonce", invoice.nonce, true), field("invoiceKey", invoice.invoiceKey, true),
      ...(explorer ? [explorer] : []), ...(notices ? [p(notices.receipt, "small muted")] : []),
      p("Evidence is available from the merchant."), p(explanation)),
    div("row controls", button("How to access the report", access), button("View receipt", showReceipt)));
}

function progress(invoice: Invoice, actions: Actions) {
  const { chain } = invoice.payout;
  const confirmed = invoice.state !== "SEEN";
  const settling = invoice.state === "SETTLING";
  const active = confirmed ? 2 : 1;
  const steps = [
    ["Seen on Zcash", "The memo and amount match."],
    [confirmed ? "Zcash confirmed" : "Pending confirmation", "Keep this invoice for reference."],
    ["Merchant payout", `The facilitator pays on ${chain} testnet.`],
    ["Receipt", "View both network records."],
  ];
  const title = settling ? "Paying merchant" : confirmed ? "Zcash confirmed" : "Payment detected";
  const summary = settling ? `The ${chain} testnet payout is in progress. No further payment is needed.`
    : confirmed ? "Your payment is confirmed. Merchant payout can begin."
    : "We found your payment on Zcash. Wait for confirmation.";
  return div("status stack",
    div("row", tag(`Step ${active + 1} of ${steps.length}`, settling ? "settling" : confirmed ? "confirmed" : "clock", "current")),
    el("h1", "", title), p(summary),
    p(`${total(invoice)} for the ${invoice.resource.toLowerCase()} at ${invoice.merchant}. Do not pay again.`),
    copyField("Memo", invoice.memo, "memo"),
    el("ol", "steps", ...steps.map(([name, body], index) => {
      const step = el("li", "step",
        el("span", "step-icon", icon(index < active ? "check" : index === active ? "pending" : "circle")),
        div("", el("b", "", el("span", "sr-only", index < active ? "Done. " : index > active ? "Next. " : ""), name),
          p(body, "small muted")));
      if (index === active) step.setAttribute("aria-current", "step");
      return step;
    })),
    notice("The merchant decides when to release the report. Keep this invoice.", "merchant"),
    checkButton("Check status", actions.check),
    button("Wallet help", () => walletHelp(actions.walletName, actions.container), "link"));
}

// Show the same number of decimals as the invoice total.
function receivedSoFar(invoice: Invoice & { state: "UNDERPAID" }) {
  const precision = amountZec(invoice.amountZatoshis).split(".")[1]?.length ?? 0;
  const [whole, fraction = ""] = amountZec(invoice.receivedZatoshis).split(".");
  const digits = fraction.padEnd(precision, "0");
  return `Received ${digits ? whole + "." + digits : whole} of ${total(invoice)}.`;
}

function underpaid(invoice: Invoice & { state: "UNDERPAID" }, actions: Actions) {
  const amount = amountZec(due(invoice));
  return div("status stack",
    el("h1", "", "Amount still due"),
    div("value", amount + " ZEC"),
    p(`${receivedSoFar(invoice)} Check for pending payments first. Do not pay the full amount again.`),
    p(`Use the original memo before ${expiry(invoice)}.`, "small muted"),
    ...(actions.notices ? [p(actions.notices.invoice, "small muted")] : []),
    div("receipt stack", merchant(invoice), recipient(invoice, actions.canRequest)),
    walletOptions(actions), disclosure(invoice));
}

function support(invoice: Invoice) {
  return invoice.supportContact ?? "[merchant support contact]";
}

function panel(invoice: Invoice, title: string, ...content: Node[]) {
  return div("status stack panel", el("h1", "", title), ...content,
    div("stack rule", merchant(invoice), copyField("Memo", invoice.memo, "memo")),
    disclosure(invoice));
}

// The facilitator accepts a payment for some time after the page stops asking for one.
function windowClosed(invoice: Invoice, { check }: Actions) {
  return panel(invoice, "Payment window closed",
    p("Payment window ended " + expiry(invoice), "small muted"),
    ...(invoice.state === "UNDERPAID" ? [p(receivedSoFar(invoice))] : []),
    p("Do not send to this invoice now. If you already sent your payment, keep this page open. We are still checking for it."),
    p(`If nothing changes, contact merchant support at ${support(invoice)} before starting over.`),
    checkButton("Check status", check));
}

const reviewReason: Record<ReviewReason, string> = {
  late: "Your payment reached the Zcash chain after the deadline of this invoice.",
  dropped: "A payment that we saw is not on the Zcash chain.",
  underpaid: "The payments that we found are less than the amount due.",
};

function review(invoice: Invoice & { state: "UNDER_REVIEW" }, { check }: Actions) {
  const { receivedZatoshis } = invoice;
  return panel(invoice, "Payment under review",
    p(reviewReason[invoice.reason]),
    p(`Do not send again. Contact merchant support at ${support(invoice)} and give them these details.`),
    field("Amount due", total(invoice)),
    field("Received", (receivedZatoshis ? amountZec(receivedZatoshis) : "0") + " ZEC"),
    ...invoice.transactionIds.map(id => field("Zcash transaction", id, true)),
    checkButton("Check status", check));
}

function failedPayout(invoice: Invoice, { check }: Actions) {
  return panel(invoice, "Merchant payout failed",
    p("We received your Zcash payment. Do not send more."),
    p(`Keep your invoice and contact merchant support at ${support(invoice)}.`),
    checkButton("Check status", check));
}

function payoutMismatch(invoice: Invoice) {
  return panel(invoice, "Merchant payout needs review",
    p("We received your Zcash payment. Do not send more."),
    p(`The payout on record does not match this invoice. Keep your invoice and contact merchant support at ${support(invoice)}.`));
}

function expired(invoice: Invoice) {
  return panel(invoice, "The invoice closed",
    p("Payment window ended " + expiry(invoice), "small muted"),
    p(`Do not send to this invoice. If you already sent funds, check with merchant support at ${support(invoice)} before starting over.`),
    p("A new invoice needs a new memo. Late payments may be lost.", "small muted"));
}

// No default: a state added to the shared table fails the type check until it has a view.
export function statusView(invoice: Invoice, actions: Actions, payable: boolean): HTMLElement {
  switch (invoice.state) {
    case "CREATED": return payable ? checkout(invoice, actions) : windowClosed(invoice, actions);
    case "UNDERPAID": return payable ? underpaid(invoice, actions) : windowClosed(invoice, actions);
    case "SEEN":
    case "CONFIRMED":
    case "SETTLING": return progress(invoice, actions);
    case "UNDER_REVIEW": return review(invoice, actions);
    case "FAILED_PAYOUT": return failedPayout(invoice, actions);
    case "PAYOUT_MISMATCH": return payoutMismatch(invoice);
    case "SETTLED": return settled(invoice, actions);
    case "EXPIRED": return expired(invoice);
  }
}
