import { due, type Invoice } from "../core/invoice-source.ts";
import { amountZec } from "../core/zip321.ts";
import { button, div, el, icon, label, notice, openDialog, p, tag } from "./elements.ts";
import { renderQr } from "./qr.ts";
import { walletHelp } from "./recovery.ts";
import {
  checkButton, disclosure, expiry, field, merchant, mobileButton, payControl, total, type Actions,
} from "./request.ts";

const explanation = "Your wallet shows the Zcash payment you made. This shows the payout it caused. The published viewing key does not open payments made here.";

function settled(invoice: Invoice & { state: "SETTLED" }, { notices, container }: Actions) {
  const { payout } = invoice;
  const explorer = el("a", "link", "View payout on " + payout.chain + " testnet", icon("external"));
  explorer.href = invoice.explorerUrl;
  explorer.referrerPolicy = "no-referrer";
  function showReceipt() {
    openDialog(invoice.resource, [
      p(invoice.merchant + " · Merchant paid"),
      field("Shielded Zcash", total(invoice)), field(payout.chain + " testnet", payout.amount),
      field("Memo", invoice.memo, true),
      p("Keep the original invoice to check delivery with the merchant.", "small"),
      ...(notices ? [p(notices.receipt, "small muted")] : []),
    ], "Close receipt", container);
  }
  function access() {
    openDialog("How to access the report", [
      p("Return to the report and save both network records."),
      p("The merchant decides when to release the report. Keep this invoice."),
      p("Wait for confirmation. Check access without paying again."),
    ], "Close", container);
  }
  return div("status stack",
    div("stack center success", div("seal", icon("check", 40)), el("h1", "", "Merchant paid"),
      p("Check access with the merchant.", "small")),
    div("receipt stack", merchant(invoice), div("tear"),
      field("Memo", invoice.memo, true), field("Paid on Zcash", total(invoice)),
      field("Settled on " + payout.chain, payout.amount), div("row", icon("settled"), label("Settled"))),
    p("Payout is complete. Keep your receipt with both records."),
    p(`The receipt shows both amounts. The merchant and payout amount are public on ${payout.chain}.`, "small muted"),
    div("stack panel evidence",
      field("Nonce", invoice.nonce, true), field("invoiceKey", invoice.invoiceKey, true),
      explorer, ...(notices ? [p(notices.receipt, "small muted")] : []),
      el("code", "command", `verify-evidence --nonce ${invoice.nonce}`), p(explanation)),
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
  const summary = settling ? `The ${chain} payout is in progress. No further payment is needed.`
    : confirmed ? "Your payment is confirmed. Merchant payout can begin."
    : "We found your payment on Zcash. Wait for confirmation.";
  const next = settling ? `Await ${chain} event` : confirmed ? "Prepare payout" : "Check amount";
  return div("status stack",
    div("split", tag(invoice.state, settling ? "settling" : confirmed ? "confirmed" : "clock", "current"),
      label(next)),
    el("h1", "", title), p(summary),
    p(`${total(invoice)} for the ${invoice.resource.toLowerCase()} at ${invoice.merchant}. Do not pay again.`),
    field("Memo", invoice.memo, true),
    el("ol", "steps", ...steps.map(([name, body], index) => {
      const step = el("li", "step",
        el("span", "step-icon", icon(index < active ? "check" : index === active ? "pending" : "circle")),
        div("", el("b", "", name), p(body, "small muted")));
      if (index === active) step.setAttribute("aria-current", "step");
      return step;
    })),
    notice("The merchant decides when to release the report. Keep this invoice.", "merchant"),
    checkButton("Check status", actions.check),
    button("Wallet help", () => walletHelp(actions.walletName, actions.container), "link"));
}

function underpaid(invoice: Invoice & { state: "UNDERPAID" }, actions: Actions) {
  const amount = amountZec(due(invoice));
  const precision = amountZec(invoice.amountZatoshis).split(".")[1]?.length ?? 0;
  const [whole, fraction = ""] = amountZec(invoice.receivedZatoshis).split(".");
  const digits = fraction.padEnd(precision, "0");
  const received = digits ? whole + "." + digits : whole;
  const title = `Review ${amount} ZEC balance`;
  const link = mobileButton(title, actions);
  const card = div("stack");
  function scan() {
    const figure = el("figure", "qr");
    openDialog("Scan with your phone", [p("Check for pending sends first. Do not pay the full amount again."),
      p("Switch your wallet to testnet. Keep the memo unchanged.", "small"),
      figure, field("Balance", amount + " ZEC"), el("bdi", "address", invoice.address),
      field("Memo", invoice.memo, true), p("Invoice expires at " + expiry(invoice), "small")], "Close", card);
    renderQr(actions.href, actions.encoder).then(svg => figure.append(svg)).catch(() => {
      figure.replaceWith(notice("QR code unavailable. Use the wallet link on your phone."));
    });
  }
  card.append(
    div("split", tag("UNDERPAID", "warning", "solid"), label("From SEEN")),
    el("h1", "", "Amount still due"),
    p(`Received ${received} of ${total(invoice)}. Check for pending sends first. Do not pay the full amount again.`),
    p(`Use the original memo before ${expiry(invoice)}. Full payment returns the invoice to SEEN.`, "small muted"),
    p("Switch your wallet to testnet. Test coins only.", "small"),
    ...(actions.notices ? [p(actions.notices.invoice, "small muted")] : []),
    div("mobile", payControl(link)),
    div("desktop row", payControl(button(title, () => actions.review("browser"))), button("View QR code", scan, "link")),
    div("feedback"), checkButton("Check status", actions.check));
  return card;
}

function exception(invoice: Invoice, actions: Actions, cutoff: boolean) {
  const { chain } = invoice.payout;
  const card = div("status stack panel");
  if (invoice.state === "FAILED_PAYOUT") {
    card.append(div("split", tag(invoice.state, "refused", "solid"), label("From SETTLING")),
      el("h1", "", "Merchant payout failed"),
      p("We received your Zcash payment. Do not send more. Keep your invoice for support."),
      p(`The facilitator retries the ${chain} payout with the same invoice key.`, "small muted"),
      button("View payout steps", () => openDialog("Merchant payout", [
        p(`Wait for confirmation and start the ${chain} payout.`),
        p("Record settlement or retry a failed payout under the same key."),
        p("Check access without paying again."),
      ], "Close", actions.container)), checkButton("Check status", actions.check));
  } else if (invoice.state === "UNDERPAID" && !cutoff) {
    card.append(underpaid(invoice, actions));
  } else {
    card.append(div("split", tag(cutoff ? "Payment window ended" : "EXPIRED", "clock", "solid"), label("After cutoff")),
      el("h1", "", "The invoice closed"),
      p("Do not send to this invoice. If you already sent funds, check with support before starting over."),
      p("A new invoice needs a new memo. Late payments may be lost.", "small muted"),
      checkButton("Check payment status", actions.check));
  }
  card.append(div("stack rule", merchant(invoice), field("Memo", invoice.memo, true)),
    disclosure(invoice));
  return card;
}

export function statusView(invoice: Invoice, actions: Actions, cutoff: boolean) {
  switch (invoice.state) {
    case "SETTLED": return settled(invoice, actions);
    case "SEEN":
    case "CONFIRMED":
    case "SETTLING": return progress(invoice, actions);
    default: return exception(invoice, actions, cutoff);
  }
}
