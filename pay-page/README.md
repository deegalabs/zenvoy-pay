# zenvoy-pay checkout demo

The root page and `/production.html` show **Payments unavailable**. Both load `assets/production.js` and ignore query parameters. The HTTP invoice source is still unwired. The [NoirWallet provider binding](../docs/spikes/2026-12-22-noirwallet-sdk.md) is tested with simulated requests only.

Only [the local demo](http://127.0.0.1:8080/demo.html) simulates checkout. It uses a public test address, fictional invoices and fake wallets. **Continue to wallet** advances the simulation without opening a wallet or broadcasting a transaction. **Do not pay the QR code or use the receipt as evidence.** The explorer link has no corresponding payout.

## Run locally

Use Node 24 or newer. From `pay-page/`, run the following commands and open `http://127.0.0.1:8080/demo.html`.

```sh
npm ci
npm test
npm run check
npm run build
npm run test:qr
python3 -m http.server 8080 --bind 127.0.0.1 --directory hosted
```

`npm test` checks dependency licences offline. With registry access, run `npm run audit:deps` to check for vulnerabilities. High and critical findings fail the audit.

The build writes `assets/main.js` for `hosted/demo.html` and `assets/production.js` for both disabled entry pages. Only named demo scenarios affect the simulation. Query parameters cannot override the recipient, nonce, amount, network or explorer.

- Open `/demo.html?state=UNDERPAID` for the balance or `/demo.html?state=SETTLED` for the sample receipt. Other invoice states are `CREATED`, `SEEN`, `CONFIRMED`, `UNDER_REVIEW`, `SETTLING`, `FAILED_PAYOUT`, `PAYOUT_MISMATCH` and `EXPIRED`.
- Preview recovery with `/demo.html?state=LOADING`, replacing the state with `EMPTY`, `INVALID`, `INVALID_MEMO`, `OFFLINE`, `CLOSED`, `CHANGED`, `REGRESSED`, `PENDING`, `OPENED`, `UNKNOWN`, `DECLINED`, `MISSING_WALLET`, `WRONG_NETWORK` or `NO_HANDLER`.
- Try `/demo.html?wallet=mainnet` or `?wallet=missing` for the browser wallet, `?wallet=no-handler` for **Open in wallet** or **Open in a wallet app**, or `?wallet=declined` or `?wallet=unknown` for either route.

## Invoice and retry rules

The [v1 invoice profile](spec/v1.md) defines the decoded fields. The invoice states and their order belong to section 3 of the [facilitator spec](../spec/v1.md#3-invoice-states): the page imports `spec/vectors/states.json`. The checkout pins the first valid terms in memory. Backward status, a smaller credited amount or changed terms stop payment. At the local deadline the page stops asking for payment and keeps following the invoice, because the facilitator can still accept a payment that is on its way. Both wallet adapters must report testnet before dispatch. A protocol handler without a network check stays blocked.

Before contacting a wallet the checkout records a nonce marker in tab session storage. A reload with that marker blocks another payment even if the source offers a payable balance. Check wallet history and contact the merchant when uncertain. The marker stores no address or amount. It does not coordinate separate tabs or survive clearing session data. If storage is unavailable the checkout fails closed. The demo reuses a single nonce, so use a fresh browser session for independent simulations.

## Hosting requirements

Use `pay-page/` as the Vercel project root and keep the files outside it available to the build (**Include source files outside of the Root Directory in the Build Step**), because the bundle includes `../spec/vectors/states.json`. The install runs `npm ci` with dependency scripts disabled. The output directory is `hosted/`, which includes the labelled preview at `/demo.html`. Restrict preview access and exclude the demo and its bundle before enabling live payments.

`vercel.json` sets the content security policy, framing denial, no referrer, MIME sniffing protection and a restrictive permissions policy on all paths. Verify deployed responses before release. The local Python server supplies no framing headers.

## Folders

- `core/` validates invoices and receivers, builds ZIP-321 requests and checks the wallet network.
- `wallets/` contains the adapter contract, protocol handoff and injected NoirWallet provider adapter.
- `ui/` renders the checkout, dialogs, recovery and receipt. Only `qr.ts` loads the encoder.
- `hosted/` supplies the static pages, styles and demo wiring. `test/` contains the Node tests.
