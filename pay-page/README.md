# zenvoy-pay checkout demo

This testnet x402 checkout displays a shielded Zcash payment request. **Continue to wallet** hands the request to a wallet for review and confirmation. The page never confirms a payment.

The bundled site is a **demo**. It uses a test vector address, fake wallet responses and simulated invoice updates. Continuing advances the example without opening a wallet or broadcasting a transaction. The explorer link has no corresponding payout. Do not pay the demo QR code or use a demo receipt as evidence.

## Run locally

Use Node 24 or newer. From `pay-page/`, install the locked packages, run the checks and open [the local demo](http://127.0.0.1:8080/).

```sh
npm ci
npm test
npm run test:qr
npm run check
npm run build
python3 -m http.server 8080 --bind 127.0.0.1 --directory hosted
```

The build writes separate demo and production bundles. The demo at `hosted/index.html` uses `assets/main.js`. Only the named state and wallet scenarios below affect it. URL parameters cannot override the recipient, nonce, amount, network or explorer. Both wallet routes, the QR code and the copy buttons are available at every width when the browser wallet is detected.

- Try `?state=UNDERPAID` for the remaining balance or `?state=SETTLED` for the receipt. Other states are `CREATED`, `SEEN`, `CONFIRMED`, `SETTLING`, `EXPIRED` and `FAILED_PAYOUT`.
- Preview recovery with `?state=LOADING`, `EMPTY`, `INVALID_MEMO`, `OFFLINE`, `UNKNOWN`, `DECLINED`, `MISSING_WALLET`, `WRONG_NETWORK` or `NO_HANDLER`.
- Try `?wallet=mainnet` or `?wallet=missing` for the browser wallet, `?wallet=no-handler` for **Open in wallet**, or `?wallet=declined` or `?wallet=unknown` for either route.

## Hosting requirements

Use `pay-page/` as the Vercel project root. `vercel.json` builds and serves `hosted/` with the page's resource policy, `frame-ancestors 'none'`, `X-Frame-Options: DENY`, no referrer, MIME sniffing disabled and a restrictive permissions policy. The local Python server supplies no framing headers. Check deployed responses before release.

The root page is a demo. The separate `production.html` and `assets/production.js` entry disables payments while `HttpInvoiceSource` and real wallet adapters are unwired. Keep the demo out of a live deployment. Both wallet routes require a confirmed testnet network. A protocol handler without a network check stays blocked. Have the merchant supply `supportContact` on the invoice for expired requests and failed payouts. The fallback is `[merchant support contact]`.

## Folders

- `core/` validates invoice fields, amounts, expiry and receiver lists, builds ZIP-321 requests and checks the wallet network. The HTTP source is a stub.
- `wallets/` contains the adapter contract, URI handoff and caller-supplied NoirWallet SDK interface.
- `ui/` renders the custom element, dialogs, recovery and receipt. Only `qr.ts` loads the encoder.
- `hosted/` supplies the static shell, styles and demo wiring. `test/` contains the Node tests.
