# ZenvoyPay checkout and demo

The checkout reads testnet invoices from the shop's proxy. The shipped [shop registry](core/registry.ts) is empty. Until a shop is added, every production link shows **Checkout unavailable** and makes no invoice request. The [NoirWallet provider binding](../docs/spikes/2026-12-22-noirwallet-sdk.md) has been tested with simulated requests only.

Only [the local demo](http://127.0.0.1:8080/demo.html) simulates checkout. It uses a public test address, fictional invoices and fake wallets. **Continue to wallet** advances the simulation without opening a wallet or broadcasting a transaction. **Do not pay the QR code or use the receipt as evidence.** The explorer link has no corresponding payout.

## Run locally

Use Node 24 or newer. From `pay-page/`, run the following commands and open `http://127.0.0.1:8080/demo.html`.

```sh
npm ci
npm test
npm run check
npm run build
npm run test:qr
python3 -m http.server 8080 --bind 127.0.0.1 --directory dist
```

`npm test` checks dependency licences offline. With registry access, run `npm run audit:deps` to check for vulnerabilities. High and critical findings fail the audit.

The build writes the static site to `dist/`. Only `demo.html` loads `assets/main.js`. The root and `production.html` load `assets/production.js`. Only named demo scenarios affect the simulation. Query parameters cannot override the recipient, nonce, amount, network or explorer.

- Open `/demo.html?state=UNDERPAID` for the balance or `/demo.html?state=SETTLED` for the sample receipt. Other invoice states are `CREATED`, `SEEN`, `CONFIRMED`, `UNDER_REVIEW`, `SETTLING`, `FAILED_PAYOUT`, `PAYOUT_MISMATCH` and `EXPIRED`.
- Preview recovery with `/demo.html?state=LOADING`, replacing the state with `EMPTY`, `INVALID`, `INVALID_MEMO`, `OFFLINE`, `CLOSED`, `CHANGED`, `REGRESSED`, `PENDING`, `OPENED`, `UNKNOWN`, `DECLINED`, `MISSING_WALLET`, `WRONG_NETWORK` or `NO_HANDLER`.
- Try `/demo.html?wallet=mainnet` or `?wallet=missing` for the browser wallet, `?wallet=no-handler` for **Open in wallet** or **Open in a wallet app**, or `?wallet=declined` or `?wallet=unknown` for either route.

## Connect a shop

Add a public entry to `shops` in [core/registry.ts](core/registry.ts). Use a pair `[id, settings]` so the build can catch repeated IDs. Set `origin`, `name`, the pinned testnet `address` and optionally `supportContact` in the settings. Rebuild the site. For a local HTTP proxy on `localhost` or `127.0.0.1`, run `npm run build -- --development`. Keep all signing keys at the proxy. Configure the proxy to allow the pay page's origin.

Open `/#1.<merchant-id>.<nonce>.<base64url(target)>` on the pay page host. The [v1 page rules](spec/v1.md) describe the link. Keep its contents out of paths, queries and logs. Only the nonce goes to the shop, in the POST body. This version validates the return target and leaves navigation to the payer.

## Invoice and retry rules

The first valid read pins the terms in memory. A changed quote or a state that cannot follow the previous state stops payment. The page shows the current amount received. If it is zero, falls below the previous high or reaches the total, the page asks the payer to wait. Once the amount recovers, the page asks only for any balance still due. The countdown starts when the page requests the invoice. It counts time asleep. A later read can shorten the time left but cannot extend it. At zero, the checkout stops asking for payment and keeps reading. The shop alone decides access.

See the [polling rules](spec/v1.md#polling) for read intervals, retries and when checks stop. **Check status** skips the wait. Hiding the page pauses polling and leaves the payment deadline in force. Returning checks the time and reads at once.

The **Payment complete** receipt shows the shop payout. Open **Technical details** for the memo, nonce, `invoiceKey` and viewing key note. A BscScan testnet link appears there only when the shop supplies a valid payout transaction. The page never asks for or shows a Zcash transaction ID.

On reload, the page restores invoice progress from `localStorage` before showing payment options. It remembers the latest state after `CREATED` and the highest amount received in a valid answer. A rejected answer can establish progress but cannot set the balance.

The page checks a separate payment marker on load. It checks again and writes the marker before connecting to a wallet. Both keys use a SHA-256 hash of the shop ID and nonce. Each lasts 24 hours. An expired record is removed when a checkout is next opened, not at the 24-hour mark. A corrupt record stays until the browser's site data is cleared. A live marker means **Unknown outcome** in other tabs and after a reload. The page keeps checking the invoice. Check wallet history and contact the shop if unsure. This does not cover a QR code scanned by another device, another browser or a private window.

If hashing or storage is unavailable, the page shows **Unknown outcome** and blocks wallet requests. The demo clears both records for its sample invoice only.

After connecting and checking the wallet network, the page reads the invoice again, even while hidden. It asks the wallet to pay only if the reviewed terms and balance still match and payment is still open. If that read fails, times out or is cancelled, the page clears the marker and says no payment was sent. Check the invoice again before retrying.

NoirWallet must report a testnet Orchard account. A ZIP-321 link carries the validated testnet address. The page cannot see which network an external app uses. Check testnet in that app before paying.

## Hosting requirements

Use `pay-page/` as the Vercel project root and keep the files outside it available to the build (**Include source files outside of the Root Directory in the Build Step**), because the bundle includes `../spec/vectors/states.json`. The install runs `npm ci` with dependency scripts disabled. The output directory is `dist/`, which includes the labelled preview at `/demo.html`. Restrict preview access and exclude the demo and its bundle before enabling live payments.

The build writes the full page policy into each HTML file before any assets load. The checkout allows connections only to registry origins. The demo allows none. `vercel.json` adds a same-origin opener policy, framing denial, fixed script, style, image, base, form and object rules, no referrer, MIME sniffing protection and restricted permissions. A second default or connection rule in the header would also apply to shop reads. Verify deployed responses before release. The local Python server supplies no framing headers.

## Folders

- `core/` validates invoices and receivers, builds ZIP-321 requests and checks the wallet network.
- `wallets/` contains the adapter contract, protocol handoff and injected NoirWallet provider adapter.
- `ui/` renders the checkout, dialogs, recovery and receipt. Only `qr.ts` loads the encoder.
- `hosted/` supplies the static pages, styles and demo wiring. `test/` contains the Node tests.
