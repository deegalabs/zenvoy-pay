import { due, invoiceMemo, isFinal, payoutExplorer, type Invoice, type ReviewReason } from "../core/invoice-source.ts";
import { amountZec, decimal } from "../core/zip321.ts";
import { button, contact, controlIcon, disclosure, div, el, icon, p } from "./elements.ts";
import { walletHelp } from "./recovery.ts";
import { checkout, copyField, expiry, field, payoutText, type Actions } from "./request.ts";

function steps(invoice: Invoice) {
  const states = ["Done", invoice.state === "SEEN" ? "Waiting" : "Done",
    invoice.state === "SETTLED" ? "Done" : invoice.state === "SETTLING" ? "In progress"
      : invoice.state === "CONFIRMED" ? "Waiting" : "Next"];
  return el("ol", "steps", ...["Payment found", "Confirmed on Zcash", "Shop paid"].map((name, index) => {
    const status = states[index];
    const done = status === "Done";
    const active = status === "In progress";
    const step = el("li", "row", el("span", "marker", icon(done ? "check" : active ? "pending" : "circle")),
      el("b", "", name), el("span", "small", status));
    if (status === "Waiting" || active) step.setAttribute("aria-current", "step");
    return step;
  }));
}

function progress(invoice: Invoice, actions: Actions) {
  const title = invoice.state === "SEEN" ? "Payment found" : invoice.state === "CONFIRMED" ? "Confirmed on Zcash"
    : invoice.state === "SETTLING" ? "Paying the shop" : "Payment complete";
  const view = div("stack", el("h1", "", title), p("You do not need to do anything. Do not pay again."));
  if (!isFinal(invoice.state)) view.append(p("This page updates by itself.", "small"));
  if (invoice.state === "SETTLED") view.append(p("Return to the shop."));
  view.append(steps(invoice));
  const memo = copyField("Memo", invoiceMemo(invoice.nonce), { kind: "memo" });
  if (invoice.state !== "SETTLED") {
    view.append(disclosure("Payment details", memo),
      div("split small", button("Check status", actions.check, "quiet"),
        button("Wallet help", () => walletHelp(actions.container), "quiet")));
    return view;
  }
  view.append(div("stack compact amounts", field("You paid", amountZec(invoice.amountZatoshis) + " ZEC"),
    field("Shop received on BSC", payoutText(invoice), "payout")));
  const url = payoutExplorer(invoice);
  if (url) {
    const explorer = el("a", "quiet", "View payout on BscScan", el("bdi", "sr-only", url.host), controlIcon("external"));
    explorer.href = url.href;
    explorer.referrerPolicy = "no-referrer";
    view.append(explorer);
  }
  if (actions.notices) view.append(p(actions.notices.receipt, "small"));
  view.append(disclosure("Technical details", memo,
    field("Nonce", invoice.nonce, "code"), field("invoiceKey", invoice.invoiceKey, "code"),
    p("Evidence is available from the shop. Your wallet shows the Zcash payment you made. This shows the payout it caused. The published viewing key does not open payments made here.", "small")));
  return view;
}

function credit(invoice: Invoice & { state: "UNDERPAID" }) {
  const total = amountZec(invoice.amountZatoshis);
  const precision = total.split(".")[1]?.length ?? 0;
  const [whole, fraction = ""] = decimal(invoice.receivedZatoshis, 8).split(".");
  const digits = fraction.padEnd(precision, "0");
  const bar = el("progress");
  bar.setAttribute("max", String(invoice.amountZatoshis));
  bar.setAttribute("value", String(invoice.amountZatoshis - due(invoice)));
  bar.setAttribute("aria-label", "Amount received");
  return div("stack compact", p(`${digits ? whole + "." + digits : whole} of ${total} ZEC received`), bar);
}

const reviewReason: Record<ReviewReason, string> = {
  late: "Your payment reached the Zcash chain after the deadline.",
  dropped: "A payment that we saw is not on the Zcash chain.",
  underpaid: "We received less than the amount due.",
};

function attention(invoice: Invoice, actions: Actions, title: string, ...content: Node[]) {
  const view = div("stack", el("h1", "", title), ...content);
  if (!isFinal(invoice.state)) view.append(button("Check status", actions.check));
  view.append(contact(actions.supportContact), disclosure("Payment details",
    copyField("Memo", invoiceMemo(invoice.nonce), { kind: "memo" }), p("Payment deadline " + expiry(invoice), "small")));
  return view;
}

// No default: a state added to the shared table fails the type check until it has a view.
export function statusView(invoice: Invoice, actions: Actions, payable: boolean): HTMLElement {
  switch (invoice.state) {
    case "CREATED":
    case "UNDERPAID": {
      const partial = invoice.state === "UNDERPAID" ? [credit(invoice)] : [];
      if (due(invoice) === 0n) return attention(invoice, actions, "Checking your payment", ...partial,
        p("Your payment is being checked. Do not pay again."));
      if (!payable) return attention(invoice, actions, "Payment window closed", ...partial,
        p("Do not send to this invoice now. If you already paid, keep this page open. We are still checking for your payment."));
      if (invoice.state === "CREATED") return checkout(invoice, actions);
      const view = checkout(invoice, actions, ...partial,
        p("Check for pending payments first. Pay only the difference with the same memo.", "small"));
      view.append(contact(actions.supportContact));
      return view;
    }
    case "SEEN":
    case "CONFIRMED":
    case "SETTLING":
    case "SETTLED": return progress(invoice, actions);
    case "UNDER_REVIEW": return attention(invoice, actions, "Payment under review",
      p(reviewReason[invoice.reason]),
      field("Received", decimal(invoice.receivedZatoshis, 8) + " ZEC"),
      p("Do not send again. Share these details with the shop."));
    case "FAILED_PAYOUT":
    case "PAYOUT_MISMATCH": return attention(invoice, actions,
      invoice.state === "FAILED_PAYOUT" ? "Payment received, shop payout failed" : "Payment received, payout mismatch",
      p("We received your Zcash payment. Do not send more."),
      p((invoice.state === "PAYOUT_MISMATCH" ? "The payout does not match this invoice. " : "") +
        "This is between us and the shop. Keep your invoice."));
    case "EXPIRED": return attention(invoice, actions, "Invoice expired",
      p("Do not send to this invoice. If you already paid, check with the shop before starting over."),
      p("A new invoice needs a new memo. Late payments may be lost.", "small"));
  }
}
