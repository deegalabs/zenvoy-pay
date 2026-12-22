# zenvoy-pay checkout

A testnet x402 invoice page for shielded Zcash payments. The demo uses a fictional address, a simulated invoice source and two fake wallet handoffs. Confirming advances the example through settlement. No wallet opens, no transaction is broadcast and the sample explorer URL has no corresponding payout.

## Run

From `pay-page/`, run `node --test` with Node 24. The tests use built-in modules and an injected QR encoder. They need no installed packages.

With the exact packages in `package.json` available, run the following commands and open [the demo](http://localhost:8080/).

```sh
npm run check
npm run build
python3 -m http.server 8080 --bind 127.0.0.1 --directory hosted
```

The build writes `hosted/assets/main.js`. Serve `hosted/` as static files. Use a narrow viewport for **Open in wallet** and a wide one for QR and **Pay with NoirWallet**.

- Try `?state=UNDERPAID` or `?state=SETTLED`. The other states are `CREATED`, `SEEN`, `CONFIRMED`, `SETTLING`, `EXPIRED` and `FAILED_PAYOUT`.
- Preview recovery with `?state=LOADING`, `EMPTY`, `INVALID_MEMO`, `OFFLINE`, `UNKNOWN`, `DECLINED`, `MISSING_WALLET`, `WRONG_NETWORK` or `NO_HANDLER`.
- Try confirming with `?wallet=mainnet` or `?wallet=missing` on desktop, `?wallet=no-handler` on mobile, or `?wallet=declined` or `?wallet=unknown` on either.

## Folders

- `core/` defines the invoice source, validates the quote and memo, builds ZIP-321 requests and checks the network before payment. The HTTP source is a stub.
- `wallets/` holds the shared contract, URI handoff and caller-supplied NoirWallet SDK interface.
- `ui/` renders the checkout custom element, dialogs, recovery and receipt. Only `qr.ts` loads the encoder.
- `hosted/` supplies the static shell, styles and demo wiring. `test/` contains the Node tests.
