import {
  canPay, InvalidInvoice, invoiceMemo, MemoTooLong, validateInvoice, type Invoice, type InvoiceSource,
} from "../core/invoice-source.ts";
import { preparePayment, sendPayment } from "../core/payment.ts";
import { WalletError, type Payment, type Wallet } from "../wallets/types.ts";
import { div, el } from "./elements.ts";
import type { Encoder } from "./qr.ts";
import { recovery, type Issue } from "./recovery.ts";
import { checkout, reviewDialog, type Actions, type Route } from "./request.ts";
import { statusView } from "./status.ts";

export interface CheckoutOptions {
  source: InvoiceSource;
  nonce: string;
  walletName: string;
  browser: Wallet;
  mobile: Wallet;
  uri: (payment: Payment) => string;
  encoder: Encoder;
  initialIssue?: Issue;
}

// Preserve keyboard focus and open dialogs across unchanged polls.
function snapshot(invoice: Invoice | null) {
  return JSON.stringify(invoice, (_, value) => typeof value === "bigint" ? String(value) : value);
}

export class ZenvoyCheckout extends HTMLElement {
  #options!: CheckoutOptions;
  #invoice: Invoice | null = null;
  #issue?: Issue;
  #revision = 0;
  #busy = false;
  #poll?: number;
  #deadline?: number;
  #reading?: Promise<void>;
  #content = div("");
  #live = el("div", "sr-only");

  start(options: CheckoutOptions) {
    this.#options = options;
    this.#live.setAttribute("role", "status");
    this.#live.setAttribute("aria-live", "polite");
    this.#live.setAttribute("aria-atomic", "true");
    this.replaceChildren(this.#content, this.#live);
    this.#issue = options.initialIssue;
    this.#render();
    void this.#refresh();
    this.#poll = window.setInterval(() => void this.#refresh(), 2000);
  }

  disconnectedCallback() {
    window.clearInterval(this.#poll);
    window.clearTimeout(this.#deadline);
    this.#revision++;
  }

  #refresh(): Promise<void> {
    this.#reading ??= this.#read().finally(() => { this.#reading = undefined; });
    return this.#reading;
  }

  async #read() {
    const { source, nonce } = this.#options;
    let invoice: Invoice | null = null;
    let issue: Issue | undefined;
    try {
      if (nonce) {
        invoiceMemo(nonce);
        invoice = await source.get(nonce);
        if (invoice) validateInvoice(invoice, nonce);
      }
      if (!invoice) issue = "EMPTY";
    } catch (error) {
      invoice = null;
      issue = error instanceof MemoTooLong ? "INVALID_MEMO"
        : error instanceof InvalidInvoice ? "INVALID" : "OFFLINE";
    }
    if (!this.isConnected) return;
    if (invoice && snapshot(invoice) === snapshot(this.#invoice)) return;
    if (!invoice && !this.#invoice && this.#issue === issue) return;

    // An uncertain handoff must stay blocked even through a failed status poll.
    if (this.#issue === "UNKNOWN" || this.#issue === "PENDING") {
      if (!invoice || canPay(invoice)) return;
    }
    if (!this.#invoice && invoice && this.#issue === this.#options.initialIssue) {
      issue = this.#options.initialIssue;
    }
    this.#invoice = invoice;
    this.#issue = issue;
    this.#render();
  }

  #check = async () => {
    const revision = this.#revision;
    await this.#refresh();
    if (revision !== this.#revision) return;
    const time = new Date().toISOString().slice(11, 19);
    const message = this.#issue === "OFFLINE" ? "Cannot check invoice status."
      : `Checked at ${time} UTC · ${this.#invoice?.state ?? "No invoice here"}`;
    this.#live.textContent = message;
    let feedback = this.#content.querySelector("output");
    if (!feedback) {
      feedback = el("output", "feedback center");
      this.#content.firstElementChild?.append(feedback);
    }
    feedback.textContent = message;
  };

  #resume = () => {
    if (this.#issue === "UNKNOWN" || this.#issue === "PENDING" || !this.#invoice) {
      void this.#check();
      return;
    }
    this.#issue = undefined;
    this.#render();
  };

  #render() {
    this.#revision++;
    window.clearTimeout(this.#deadline);
    const focused = this.#content.contains(document.activeElement);
    this.#content.querySelector("dialog")?.close("changed");
    const invoice = this.#invoice;
    const { nonce, walletName, encoder, uri } = this.#options;
    let view: HTMLElement;
    if (!invoice || this.#issue) {
      view = recovery(this.#issue ?? "LOADING", walletName, this.#resume);
    } else {
      const payable = canPay(invoice);
      const actions: Actions = {
        walletName, encoder, check: this.#check,
        href: payable ? uri(preparePayment(invoice, nonce)) : "",
        review: route => this.#review(invoice, route),
      };
      view = invoice.state === "CREATED" && payable ? checkout(invoice, actions)
        : statusView(invoice, actions, !payable && (invoice.state === "CREATED" || invoice.state === "UNDERPAID"));
      if (payable) {
        this.#deadline = window.setTimeout(() => this.#render(),
          Math.min(2_147_483_647, Math.max(0, invoice.expiresAt - Date.now())));
      }
    }

    this.#content.replaceChildren(view);
    const title = view.querySelector("h1")!;
    document.title = title.textContent + " · Testnet · zenvoy402";
    this.#live.textContent = title.textContent;
    if (focused) {
      title.tabIndex = -1;
      title.focus();
    }
  }

  #review(invoice: Invoice, route: Route) {
    if (this.#busy || this.#issue || this.#invoice !== invoice || !canPay(invoice)) return;
    const name = route === "mobile" ? "Mobile wallet" : this.#options.walletName + " review";
    const dialog = reviewDialog(invoice, name, () => void this.#send(invoice, route), () => {
      this.#live.textContent = "Cancelled. No funds sent.";
      const output = this.#content.querySelector("output");
      if (output) output.textContent = this.#live.textContent;
    });
    this.#content.append(dialog);
    dialog.showModal();
  }

  async #send(invoice: Invoice, route: Route) {
    if (this.#busy) return;
    this.#busy = true;
    const revision = this.#revision;
    const current = () => this.isConnected && this.#revision === revision;
    try {
      await this.#refresh();
      if (!current()) return;
      await sendPayment(invoice, this.#options.nonce, this.#options[route], current);
      if (!current()) return;
      this.#issue = "PENDING";
    } catch (error) {
      if (!current()) return;
      this.#issue = error instanceof InvalidInvoice ? undefined
        : error instanceof WalletError ? error.reason : "UNKNOWN";
    } finally {
      this.#busy = false;
    }
    this.#render();
    await this.#refresh();
  }
}

customElements.define("zenvoy-checkout", ZenvoyCheckout);
