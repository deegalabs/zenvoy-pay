# zenvoy-pay checkout

This testnet x402 checkout displays a shielded Zcash payment request. **Continue to wallet** hands the request to a wallet for review and confirmation. The page never confirms a payment.

The bundled site is a **demo**. It uses a test vector address, fake wallet responses and simulated invoice updates. Continuing advances the example without opening a wallet or broadcasting a transaction. The explorer link has no corresponding payout. Do not pay the demo QR code or use a demo receipt as evidence.

## Run locally

From `pay-page/` with Node 24, run `node --test` for the dependency-free checks. Only the production QR test skips if its package is absent. `npm run test:qr` requires the encoder and fails if it is missing.

This checkout has no lockfile yet. On a networked machine, first run `npm install --package-lock-only --ignore-scripts`, review the resolved versions and integrity hashes, and commit the lockfile. With that file in place, run the following commands and open [the local demo](http://127.0.0.1:8080/).

```sh
npm ci --ignore-scripts
npm test
npm run test:qr
npm run check
npm run build
python3 -m http.server 8080 --bind 127.0.0.1 --directory hosted
```

The build writes `hosted/assets/main.js`. Both wallet routes, the QR code and the copy buttons are available at every width when the browser wallet is detected.

- Try `?state=UNDERPAID` for the remaining balance or `?state=SETTLED` for the receipt. Other states are `CREATED`, `SEEN`, `CONFIRMED`, `SETTLING`, `EXPIRED` and `FAILED_PAYOUT`.
- Preview recovery with `?state=LOADING`, `EMPTY`, `INVALID_MEMO`, `OFFLINE`, `UNKNOWN`, `DECLINED`, `MISSING_WALLET`, `WRONG_NETWORK` or `NO_HANDLER`.
- Try `?wallet=mainnet` or `?wallet=missing` for the browser wallet, `?wallet=no-handler` for **Open in wallet**, or `?wallet=declined` or `?wallet=unknown` for either route.

## Hosting requirements

The host **must send both HTTP response headers** on every checkout document, including invoice URLs with query parameters.

```http
Content-Security-Policy: frame-ancestors 'none'
X-Frame-Options: DENY
```

Keep the resource policy in `hosted/index.html`. Browsers ignore [`frame-ancestors`](https://developer.mozilla.org/en-US/docs/Web/HTTP/Reference/Headers/Content-Security-Policy/frame-ancestors) in a meta policy. The local Python server above supplies no framing headers. Check the final document response in the deployed site's browser network panel before release.

Keep `hosted/main.ts`, the demo query parameters and preview notices out of production. A production entry point must supply an invoice source, wallet adapters that require confirmation in the wallet, and a payment URI builder. Have the merchant supply `supportContact` on the invoice for expired requests and failed payouts. The fallback is `[merchant support contact]`.

## Folders

- `core/` validates invoice fields, amounts, expiry and receiver lists, builds ZIP-321 requests and checks the wallet network. The HTTP source is a stub.
- `wallets/` contains the adapter contract, URI handoff and caller-supplied NoirWallet SDK interface.
- `ui/` renders the custom element, dialogs, recovery and receipt. Only `qr.ts` loads the encoder.
- `hosted/` supplies the static shell, styles and demo wiring. `test/` contains the Node tests.
