import { HttpInvoiceSource, paymentNetwork } from "../core/invoice-source.ts";
import "../ui/checkout.ts";
import type { ZenvoyCheckout } from "../ui/checkout.ts";
import { encodeQr } from "../ui/qr.ts";
import { noirProvider, noirWallet } from "../wallets/noir.ts";
import { paymentUri, zip321Wallet } from "../wallets/zip321.ts";

// The static pages omit the checkout until the invoice service is wired.
const checkout = document.querySelector<ZenvoyCheckout>("zenvoy-checkout");
const nonce = checkout?.dataset.nonce;
if (checkout && nonce) {
  checkout.start({
    nonce, source: new HttpInvoiceSource(),
    walletName: "NoirWallet",
    get detected() { return noirProvider(window) !== undefined; },
    get browser() { return noirWallet(noirProvider(window)); },
    // Invoice validation permits only testnet. The URI handler cannot report its network.
    mobile: zip321Wallet(uri => window.location.assign(uri), async () => paymentNetwork),
    uri: paymentUri, encoder: encodeQr,
  });
} else {
  document.querySelector("#invoice h1")!.textContent = "Payments unavailable. The invoice service is not connected.";
}
