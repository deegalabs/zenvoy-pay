import { due, type Invoice } from "../core/invoice-source.ts";
import { amountZec } from "../core/zip321.ts";
import { div, el, icon } from "./elements.ts";

function summary(invoice: Invoice, paying: boolean) {
  const amount = amountZec(paying ? due(invoice) : invoice.amountZatoshis);
  const caption = paying ? invoice.state === "UNDERPAID" ? "Remaining balance" : "You pay"
    : invoice.state === "UNDER_REVIEW" ? "Amount due" : "Order total";
  const order = el("aside", "summary",
    div("product row", div("tile", icon("file", 22)),
      div("", el("strong", "", invoice.resource), div("shop", invoice.merchant))),
    div("balance", div("caption", caption),
      div("amount" + (amount.length > 9 ? " long" : ""), amount, el("small", "", " ZEC"))));
  if (paying) {
    const timer = el("span", "countdown");
    timer.setAttribute("role", "timer");
    timer.setAttribute("aria-live", "off");
    order.append(div("timer row", icon("clock"), timer));
  }
  order.setAttribute("aria-label", "Order summary");
  return order;
}

export function skeleton() {
  const bars = div("skeleton", div(""), div(""), div(""));
  bars.setAttribute("aria-hidden", "true");
  return bars;
}

export function frame(view: HTMLElement, invoice?: Invoice, paying = false, loading = false) {
  const left = invoice ? summary(invoice, paying)
    : loading ? div("summary", skeleton()) : div("placeholder", icon("file", 28), "Invoice unavailable");
  return div("frame", left, el("section", "action", view, div("feedback small")));
}
