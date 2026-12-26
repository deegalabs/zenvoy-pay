import { HttpInvoiceSource, paymentNetwork } from "../core/invoice-source.ts";
import { pageAddress } from "../core/page-address.ts";
import type { Registry } from "../core/registry.ts";
import { ZenvoyCheckout } from "../ui/checkout.ts";
import { encodeQr } from "../ui/qr.ts";
import { noirProvider, noirWallet, paymentUri, zip321Wallet } from "../wallets/index.ts";

export function startProduction(container: HTMLElement, hash: string, shops: Registry) {
  const page = pageAddress(hash, shops);
  if (!page) return;
  const { merchant, merchantId, nonce } = page;
  const checkout = new ZenvoyCheckout();
  container.replaceChildren(checkout);
  checkout.start({
    nonce, merchant, merchantId, source: new HttpInvoiceSource(merchant),
    walletName: "NoirWallet",
    get detected() { return noirProvider(window) !== undefined; },
    get browser() { return noirWallet(noirProvider(window)); },
    // Invoice validation permits only testnet. The URI handler cannot report its network.
    mobile: zip321Wallet(uri => window.location.assign(uri), async () => paymentNetwork),
    uri: paymentUri, encoder: encodeQr,
  });
  return checkout;
}
