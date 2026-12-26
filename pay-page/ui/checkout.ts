import {
  asksForPayment, canPay, clock, due, endsPayment, InvalidInvoice, invoiceMemo, isFinal, MemoTooLong,
  rejectedProgress, validateInvoice, openCutoff, remainingMs, readTimeoutMs, InvalidAnswer, type Invoice, type InvoiceSource, type State,
} from "../core/invoice-source.ts";
import type { Merchant } from "../core/registry.ts";
import { ConnectionTimeout, ReadFailed, preparePayment, sendPayment } from "../core/payment.ts";
import { WalletError, type Payment, type Wallet } from "../wallets/types.ts";
import { div, el, notice } from "./elements.ts";
import { frame, summary } from "./frame.ts";
import { Pending } from "./pending.ts";
import type { Encoder } from "./qr.ts";
import { recovery, updateAdvice, type Advice, type Issue } from "./recovery.ts";
import { reviewDialog, type Actions, type Notices, type Route } from "./request.ts";
import { statusView } from "./status.ts";

export interface CheckoutOptions {
  source: InvoiceSource;
  merchant: Pick<Merchant, "name" | "supportContact">;
  merchantId?: string;
  nonce: string;
  walletName: string;
  detected: boolean;
  browser: Wallet;
  mobile: Wallet;
  uri: (payment: Payment) => string;
  encoder: Encoder;
  notices?: Notices;
}

// Preserve keyboard focus and open dialogs across unchanged polls.
function snapshot(invoice: Invoice | null) {
  if (!invoice) return null;
  const { serverTimeMs, requestedAt, ...details } = invoice;
  return JSON.stringify(details, (_, value) => typeof value === "bigint" ? String(value) : value);
}

// Compare the original terms, independently of outages and balance updates.
function changedQuote(first: Invoice, next: Invoice) {
  return first.expiresAt !== next.expiresAt || first.address !== next.address || first.amountZatoshis !== next.amountZatoshis ||
    first.network !== next.network || first.nonce !== next.nonce || first.invoiceKey !== next.invoiceKey ||
    first.payoutAmount !== next.payoutAmount || first.payoutDecimals !== next.payoutDecimals;
}

async function readWithTimeout(source: InvoiceSource, nonce: string, controller: AbortController) {
  const { signal } = controller;
  const timer = window.setTimeout(() => controller.abort(), readTimeoutMs);
  // Even a source that ignores the signal must release the checkout.
  const aborted = new Promise<never>((_, reject) => {
    signal.addEventListener("abort", () => reject(signal.reason), { once: true });
  });
  try {
    return await Promise.race([source.get(nonce, signal), aborted]);
  } finally {
    window.clearTimeout(timer);
  }
}

export class ZenvoyCheckout extends HTMLElement {
  #options!: CheckoutOptions;
  #invoice: Invoice | null = null;
  #quote?: Invoice;
  #issue?: Issue;
  #withdrawAdvice = false;
  #cutoff!: ReturnType<typeof openCutoff>;
  #stopReason?: "CHANGED" | "REGRESSED";
  #revision = 0;
  #checks = 0;
  #busy = false;
  #latest: Invoice | null = null;
  #lastReportedAmount = 0n;
  #readIssue?: Issue;
  #unsent = false;
  #poll?: number;
  #deadline?: { timer: number; invoice: Invoice };
  #phone = window.matchMedia?.("(width < 48rem)");
  #announced = new Set<number>();
  #windowClosed = false;
  #failures = 0;
  #controller?: AbortController;
  #reading?: Promise<boolean>;
  #content = div("");
  #live = el("div", "sr-only announcements");

  #pending!: Pending;
  #ready!: Promise<void>;

  #unknown() {
    this.#issue = "UNKNOWN";
    this.#render();
  }

  #storage = (event: StorageEvent) => {
    if (this.#stopped || (this.#pending.state && endsPayment(this.#pending.state))) return;
    if (this.#pending.matches(event)) return this.#unknown();
    const progress = this.#pending.progressChanged(event);
    if (!progress) return;
    if (progress === "missing") {
      this.#withdrawAdvice = true;
      return this.#unknown();
    }
    if (this.#pending.unavailable) return this.#unknown();
    if (this.#issue) return this.#updateAdvice();
    if (this.#invoice && !this.#payable(this.#invoice)) {
      if (this.#pending.invalid || this.#invoice.state !== this.#pending.state) {
        this.#invoice = null;
        void this.#refresh();
      }
      this.#render();
    }
  };

  start(options: CheckoutOptions) {
    this.#pause();
    this.#failures = 0;
    window.addEventListener("storage", this.#storage);
    document.addEventListener("visibilitychange", this.#visibility);
    this.#phone?.addEventListener("change", this.#resize);
    this.#announced.clear();
    this.#invoice = null;
    this.#quote = undefined;
    this.#stopReason = undefined;
    this.#withdrawAdvice = false;
    this.#cutoff = openCutoff();
    this.#latest = null;
    this.#lastReportedAmount = 0n;
    this.#unsent = false;
    this.#windowClosed = false;
    this.#options = options;
    this.#live.setAttribute("role", "status");
    this.#live.setAttribute("aria-live", "polite");
    this.#live.setAttribute("aria-atomic", "true");
    this.replaceChildren(this.#content, this.#live);
    this.#issue = undefined;
    const pending = new Pending();
    this.#pending = pending;
    this.#render();
    this.#ready = pending.load(options.nonce, options.merchantId).then(blocked => {
      if (blocked && this.isConnected && this.#pending === pending) this.#unknown();
    });
    void this.#refresh();
  }

  #resize = () => {
    if (this.#content.querySelector(".paying") && !this.#content.querySelector("dialog")?.open) this.#render();
  };

  disconnectedCallback() {
    this.#phone?.removeEventListener("change", this.#resize);
    window.removeEventListener("storage", this.#storage);
    document.removeEventListener("visibilitychange", this.#visibility);
    this.#pause();
    window.clearTimeout(this.#deadline?.timer);
    this.#revision++;
  }

  get #stopped() {
    return !!this.#stopReason || (!!this.#invoice && isFinal(this.#invoice.state));
  }

  get #advice(): Advice {
    const state = this.#pending.state;
    if (this.#stopReason || this.#pending.invalid) return "none";
    if (this.#pending.unavailable) {
      if (this.#pending.marked || this.#withdrawAdvice) return "none";
      return !state || (state === "CREATED" && !this.#windowClosed) ? "other-browser" : "none";
    }
    // A malformed answer can establish expiry without establishing the invoice terms.
    return !this.#withdrawAdvice && this.#quote && (state === "CREATED" || state === "EXPIRED") ? "new-invoice" : "none";
  }

  #updateAdvice() {
    if (this.#issue !== "UNKNOWN") return;
    const advice = this.#advice;
    updateAdvice(this.#content.querySelector(".recovery")!, advice);
    const placeholder = this.#content.querySelector(".placeholder");
    if (placeholder && this.#quote) {
      placeholder.remove();
      this.#content.querySelector(".frame")!.prepend(summary(this.#quote, this.#options.merchant.name, false));
    }
    if (advice !== "other-browser") {
      window.clearTimeout(this.#deadline?.timer);
      this.#deadline = undefined;
    } else if (this.#quote && !this.#deadline) this.#tick(this.#quote);
  }

  #pause() {
    window.clearTimeout(this.#poll);
    this.#controller?.abort();
    this.#controller = undefined;
    this.#reading = undefined;
  }

  #visibility = () => {
    if (document.hidden) return this.#pause();
    // Background timers may have been delayed. Withdraw an expired request
    // before waiting for the shop, even if the next read stalls.
    if (this.#deadline) {
      window.clearTimeout(this.#deadline.timer);
      this.#tick(this.#deadline.invoice);
    }
    void this.#refresh();
  };

  #canRead(fresh = false) {
    return !this.#stopped && (fresh || !document.hidden) && this.isConnected;
  }

  #schedule() {
    if (!this.#canRead()) return;
    const state = this.#pending.state;
    const seconds = !state || asksForPayment(state) || state === "SEEN" ? 3
      : state === "CONFIRMED" || state === "SETTLING" ? 10 : 30;
    const delay = Math.min(30, seconds * 2 ** this.#failures);
    this.#poll = window.setTimeout(() => void this.#refresh(), delay * 1000);
  }

  // The last wallet check starts its own read, even on a hidden page.
  #refresh(fresh = false): Promise<boolean> {
    if (!this.#canRead(fresh)) return Promise.resolve(false);
    if (fresh) this.#pause();
    if (this.#reading) return this.#reading;
    window.clearTimeout(this.#poll);
    const controller = new AbortController();
    this.#controller = controller;
    this.#reading = this.#read(controller).then(() => {
      if (controller !== this.#controller) return false;
      this.#controller = undefined;
      this.#reading = undefined;
      this.#schedule();
      return !fresh || !!this.#latest;
    });
    return this.#reading;
  }

  async #read(controller: AbortController) {
    const { source, nonce } = this.#options;
    let invoice: Invoice | null = null;
    let issue: Issue | undefined;
    let rejected: State | undefined;
    try {
      if (nonce) {
        invoiceMemo(nonce);
        invoice = structuredClone(await readWithTimeout(source, nonce, controller));
        await this.#ready;
        if (this.#stopped || !this.isConnected || controller !== this.#controller) return;
        // Only a valid first read may establish the terms. On later reads
        // even a malformed replacement must stop the checkout.
        if (invoice && !this.#quote) validateInvoice(invoice, nonce);
        if (invoice) this.#quote ??= invoice;
        if (invoice && this.#quote && changedQuote(this.#quote, invoice)) {
          if (invoice.nonce === nonce) rejected = rejectedProgress(invoice.state);
          invoice = null;
          issue = "CHANGED";
        } else if (invoice && invoice !== this.#quote) validateInvoice(invoice, nonce);
      }
      if (!invoice) issue ??= "EMPTY";
    } catch (error) {
      await this.#ready;
      if (controller !== this.#controller || !this.isConnected) return;
      const reported = error instanceof InvalidAnswer ? error.progress ?? (error.reportedCreated ? "CREATED" : undefined)
        : invoice?.nonce === nonce ? invoice.state : undefined;
      if (error instanceof InvalidAnswer && error.credited) this.#withdrawAdvice = true;
      // A rejected CREATED can contradict known progress but cannot establish it.
      rejected = reported === "CREATED" && this.#pending.state ? reported : rejectedProgress(reported);
      invoice = null;
      issue = error instanceof InvalidAnswer && error.mismatch ? "CHANGED"
        : error instanceof MemoTooLong ? "INVALID_MEMO"
        : error instanceof InvalidInvoice ? "INVALID" : "OFFLINE";
    }
    const next = invoice?.state ?? rejected;
    const highest = this.#pending.highest;
    if (next) {
      const received = invoice?.state === "UNDERPAID" || invoice?.state === "UNDER_REVIEW" ? invoice.receivedZatoshis : undefined;
      const pending = this.#pending;
      const unavailable = pending.unavailable;
      const accepted = await pending.advance(next, received);
      if (!this.isConnected || pending !== this.#pending) return;
      if (!unavailable && pending.unavailable) this.#unknown();
      if (controller !== this.#controller) return;
      if (!accepted) {
        if (rejected && rejected !== "EXPIRED") this.#withdrawAdvice = true;
        invoice = null;
        issue ??= "REGRESSED";
      }
      if (this.#pending.invalid && invoice && asksForPayment(invoice.state)) {
        invoice = null;
        issue = "INVALID";
      }
    }
    if (issue === "OFFLINE") this.#failures++;
    else if (!issue || issue === "EMPTY") this.#failures = 0;
    this.#latest = invoice;
    this.#readIssue = issue;
    // The timer can be late, for example after the computer slept, and another view can hide the cutoff.
    const wasClosed = this.#windowClosed;
    if (this.#quote) this.#remaining(invoice ?? this.#quote);
    if (highest === this.#pending.highest && invoice && this.#invoice && snapshot(invoice) === snapshot(this.#invoice) &&
        (wasClosed === this.#windowClosed || !asksForPayment(invoice.state))) {
      // Keep the reviewed object and its handlers, but use the latest clock sample.
      if ((!this.#issue || this.#issue === "PENDING") && this.#payable(this.#invoice)) {
        window.clearTimeout(this.#deadline?.timer);
        this.#tick(this.#invoice);
      }
      return;
    }
    if (!invoice && !this.#invoice && this.#issue === issue) return;

    // An uncertain handoff must stay blocked even through a failed status poll.
    const uncertain = this.#issue === "UNKNOWN" || this.#issue === "PENDING" || this.#issue === "OPENED";
    if (issue === "CHANGED" || issue === "REGRESSED") {
      this.#stopReason = issue;
      if (uncertain) issue = "UNKNOWN";
    } else if (uncertain && invoice?.state === "EXPIRED") {
      this.#invoice = invoice;
      return this.#issue === "UNKNOWN" ? this.#updateAdvice() : this.#unknown();
    } else if (uncertain && (!invoice || asksForPayment(invoice.state))) {
      if (this.#issue === "PENDING" && this.#windowClosed) return this.#render();
      return this.#updateAdvice();
    }
    // Keep the quote that was actually rendered, even if a source reuses objects.
    this.#invoice = this.#latest;
    this.#issue = issue;
    this.#render();
  }

  #check = async () => {
    if (this.#stopped) return this.#feedback("Invoice expired. This page no longer checks it.");
    const revision = this.#revision;
    const turn = ++this.#checks;
    if (!await this.#refresh() || turn !== this.#checks) return;
    // A changed view already announces its new heading.
    if (revision !== this.#revision) return;
    if (this.#latest?.state === "EXPIRED") return this.#feedback("Invoice expired.");
    const previous = this.#lastReportedAmount;
    this.#lastReportedAmount = this.#latest?.state === "UNDERPAID" ? this.#latest.receivedZatoshis : 0n;
    if (this.#latest && this.#lastReportedAmount > 0n && this.#lastReportedAmount !== previous) {
      if (this.#checking(this.#latest)) return this.#feedback("The shop is checking your payment.");
      return this.#feedback("The shop reports a partial payment.");
    }
    const time = new Date().toISOString().slice(11, 19);
    const message = this.#latest ? `Checked at ${time} UTC. No change.`
      : "Cannot check invoice status.";
    this.#feedback(message);
  };

  #feedback(message: string) {
    this.#live.textContent = message;
    this.#content.querySelector(".feedback")!.textContent = message;
  }

  #resume = async () => {
    if (this.#stopped || this.#busy || this.#issue === "UNKNOWN" || this.#issue === "PENDING") return;
    const revision = this.#revision;
    if (!await this.#refresh()) return;
    if (revision !== this.#revision) return;
    if (!this.#latest) {
      this.#feedback("Cannot check invoice status. Try again before returning to the invoice.");
      return;
    }
    // A protocol handler cannot tell us whether the payer cancelled. Only
    // restore the latest validated quote after an explicit return and a read.
    this.#pending.clear();
    this.#invoice = structuredClone(this.#latest);
    this.#issue = undefined;
    this.#render();
  };

  // The cutoff only withdraws payment: the facilitator alone says how the invoice ends. Setting the
  // clock back does not open payment again.
  #remaining(invoice: Invoice, now = clock()) {
    const left = remainingMs(invoice, now, this.#cutoff);
    this.#windowClosed ||= left <= 0;
    return left;
  }

  #checking(invoice: Invoice) {
    return invoice.state === "UNDERPAID" && (due(invoice) === 0n || invoice.receivedZatoshis === 0n || invoice.receivedZatoshis < this.#pending.highest);
  }

  #payable(invoice: Invoice, now = clock()) {
    this.#remaining(invoice, now);
    return !this.#windowClosed && !this.#pending.invalid && this.#pending.state === invoice.state &&
      !this.#checking(invoice) && canPay(invoice, now);
  }

  #render(explanation = "") {
    this.#revision++;
    window.clearTimeout(this.#deadline?.timer);
    this.#deadline = undefined;
    const dialog = this.#content.querySelector("dialog");
    const focused = this.#content.contains(document.activeElement) || !!dialog?.open;
    if (dialog?.open) {
      explanation = this.#issue === "CHANGED" ? "The invoice changed. The dialog closed. Contact the shop."
        : this.#invoice ? "The invoice changed. The dialog closed." : "The invoice is unavailable. The dialog closed.";
      if (this.#issue === "UNKNOWN") explanation = "";
      else if (this.#invoice && !this.#issue && asksForPayment(this.#invoice.state) && this.#windowClosed) {
        explanation = "The payment window ended. The dialog closed.";
      } else if (this.#invoice && this.#payable(this.#invoice)) explanation += " Review the details again before paying.";
      dialog.close("changed");
    }
    const invoice = this.#invoice;
    const { nonce, walletName, detected, encoder, uri } = this.#options;
    const now = clock();
    const payable = !!invoice && this.#payable(invoice, now);
    if (this.#issue === "PENDING" && this.#windowClosed) this.#issue = "UNKNOWN";
    let view: HTMLElement;
    if (!invoice || this.#issue) {
      view = recovery(this.#issue ?? "LOADING", walletName, this.#check, this.#resume,
        this.#stopped, this.#options.merchant.supportContact);
    } else {
      const actions: Actions = {
        walletName, detected, phone: !!this.#phone?.matches, encoder, check: this.#check, notices: this.#options.notices,
        container: this.#content, supportContact: this.#options.merchant.supportContact,
        href: payable ? uri(preparePayment(invoice, nonce, now)) : "",
        canRequest: () => this.#canRequest(invoice),
        review: route => this.#review(invoice, route),
      };
      view = statusView(invoice, actions, payable, this.#checking(invoice));
    }
    if (this.#stopReason && this.#issue === "UNKNOWN") {
      explanation = this.#stopReason === "REGRESSED"
        ? "Payment status moved backwards."
        : "This invoice changed.";
    }
    const paying = payable && !this.#issue;
    // Keep the result of a hidden check visible when returning to the invoice.
    if (this.#unsent && !explanation && (paying || (!invoice && !this.#stopReason && this.#issue !== "UNKNOWN"))) {
      explanation = "No payment was sent." + (this.#windowClosed ? "" : paying ? " Try again." : " Check the invoice to try again.");
    }
    if (explanation) view.prepend(notice(explanation));
    this.#content.replaceChildren(frame(view, this.#options.merchant.name, invoice ?? this.#quote, paying, !invoice && !this.#issue));

    const title = view.querySelector("h1")!;
    document.title = (this.#options.notices ? "Demo · " : "") + title.innerText + " · Testnet · ZenvoyPay";
    this.#live.textContent = "";
    if (focused) {
      title.tabIndex = -1;
      title.focus();
    }
    if (invoice && payable && (paying || this.#issue === "PENDING")) this.#tick(invoice, now);
    else if (this.#issue === "UNKNOWN") this.#updateAdvice();
    // Give the mounted live region a frame before its first message. A
    // focused heading speaks for itself, so announce only additional context.
    const revision = this.#revision;
    window.requestAnimationFrame(() => {
      if (this.#revision !== revision || this.#live.textContent) return;
      this.#live.textContent = focused ? explanation : [title.innerText, explanation].filter(Boolean).join(". ");
    });
  }

  // Update only the clock between renders. The same timer withdraws the
  // request at the cutoff, including while wallet confirmation is pending.
  #tick(invoice: Invoice, now = clock()) {
    if (!this.#payable(invoice, now)) {
      if (this.#issue === "UNKNOWN") this.#updateAdvice();
      else this.#render();
      return;
    }
    const remaining = this.#remaining(invoice, now);
    const timer = this.#content.querySelector(".countdown");
    if (timer) {
      const seconds = Math.ceil(remaining / 1000);
      const pad = (value: number) => String(value).padStart(2, "0");
      if (timer.textContent && (seconds === 300 || seconds === 60) && !this.#announced.has(seconds)) {
        this.#announced.add(seconds);
        this.#live.textContent = seconds === 300 ? "5 minutes left" : "1 minute left";
      }
      timer.textContent = pad(Math.floor(seconds / 60)) + ":" + pad(seconds % 60) + " left";
    }
    const delay = Math.ceil(remaining % 1000 || 1000);
    this.#deadline = { invoice, timer: window.setTimeout(() => this.#tick(invoice), delay) };
  }

  // If this check notices the cutoff before the timer, render the closed window now.
  // The next read of the same invoice sees no change and skips rendering.
  #canRequest(invoice: Invoice) {
    if (this.#busy || this.#issue || this.#invoice !== invoice) return false;
    if (this.#payable(invoice)) return true;
    this.#render();
    return false;
  }

  #review(invoice: Invoice, route: Route) {
    if (!this.#canRequest(invoice)) return;
    if (route === "browser" && !this.#options.detected) {
      this.#render(this.#options.walletName + " unavailable. Scan the QR code or open the payment link.");
      return;
    }
    const dialog = reviewDialog(invoice, this.#options.merchant.name, route, this.#options.notices?.review,
      () => this.#canRequest(invoice),
      review => void this.#handoff(invoice, route, review),
      () => {
        if (this.#invoice === invoice) this.#feedback("Cancelled. Wallet request closed.");
      });
    const phone = this.#phone?.matches;
    dialog.addEventListener("close", () => {
      if (!dialog.returnValue && phone !== this.#phone?.matches) this.#resize();
    }, { once: true });
    this.#content.append(dialog);
    dialog.showModal();
  }

  #failedCheck(pending: Pending, current: boolean) {
    if (pending === this.#pending && this.#stopReason) return;
    const cleared = pending.clear();
    // The cutoff can replace the pending view while the last read is in flight.
    const expired = this.#windowClosed && pending === this.#pending && this.#issue === "UNKNOWN";
    if (current || (this.isConnected && expired && cleared)) {
      this.#unsent = true;
      this.#invoice = null;
      this.#issue = this.#readIssue ?? "OFFLINE";
      this.#render();
    }
  }

  async #handoff(invoice: Invoice, route: Route, dialog: HTMLDialogElement) {
    // Keep Cancel and Escape available through the review read. A changed
    // invoice closes the review with the same notice as an automatic poll.
    if (!await this.#refresh()) {
      if (this.isConnected && dialog.open) dialog.close();
      return;
    }
    if (!dialog.open || !this.isConnected || this.#busy || this.#invoice !== invoice || this.#issue) return;
    dialog.close("continue");
    this.#busy = true;
    this.#unsent = false;
    this.#issue = "PENDING";
    this.#render();
    const revision = this.#revision;
    const pending = this.#pending;
    const current = () => this.isConnected && this.#revision === revision;
    try {
      if (!pending.claim()) throw new WalletError("UNKNOWN");
      const result = await sendPayment(invoice, this.#options.nonce, this.#options[route],
        () => current() && this.#payable(invoice) && snapshot(invoice) === snapshot(this.#latest),
        () => this.#refresh(true));
      if (current() && "noTxid" in result) {
        this.#issue = "OPENED";
        this.#render();
      }
    } catch (error) {
      if (error instanceof ReadFailed) return this.#failedCheck(pending, current());
      if (!current()) return;
      if (error instanceof InvalidInvoice || error instanceof ConnectionTimeout) {
        pending.clear();
        this.#invoice = this.#latest;
        this.#issue = undefined;
        this.#render(error instanceof ConnectionTimeout ? "Wallet connection timed out. No payment was sent."
          : this.#invoice ? "The invoice changed or expired. The wallet request stopped." : "");
      } else {
        this.#issue = error instanceof WalletError ? error.reason : "UNKNOWN";
        if (this.#issue !== "UNKNOWN") pending.clear();
        this.#render();
      }
    } finally {
      this.#busy = false;
    }
    if (this.isConnected) await this.#refresh();
  }
}

customElements.define("zenvoy-checkout", ZenvoyCheckout);
