# Pay page build and audit fixes

The four audits cover `df726aa`. These notes cover the pay-page fixes on `zv/ui-pay-page-build`. The missing npm lockfile accounts for both open findings.

## Brief

| Rule | Implementation and limits |
| --- | --- |
| 1 | One TypeScript package with four source folders, a native checkout element and plain CSS. |
| 2 | The only runtime dependency is qrcode-generator 2.0.4. TypeScript 6.0.3 and esbuild 0.28.2 are pinned. The offline npm cache lacks the metadata to generate a lockfile. |
| 3 | ZIP-321 and the caller-supplied NoirWallet client share a wallet contract. Tests use the adapters with simulated clients. No SDK is installed. |
| 4 | Payout labels and explorer URLs come from the invoice. The server selects the chain. |
| 5 | The checkout polls every two seconds and covers eight states and the recovery screens. The demo simulates both wallets and the source. HTTP still throws `not wired yet`. |
| 6 | ZIP-321 tests cover integer amounts, unpadded base64url and the 512-byte memo limit. The page checks the testnet Unified Address checksum and receiver list. The wallet validates the receiver key. |
| 7 | The nonce and exact versioned memo are checked before connecting. A changed quote stops the handoff. |
| 8 | Payment controls carry testnet badges and switch instructions. A mainnet report blocks payment. ZIP-321 reports an unknown network. |
| 9 | Settlement includes both identifiers, explorer host and link, verification command and required viewing-key text. Demo evidence is simulated. |
| 10 | Both routes, QR and copy controls work at all tested widths for the full amount and remaining balance. Scanning or pasting the URI in a wallet skips page review. Page buttons open review first. |
| 11 | Node tests cover announcements, focus and labels. Firefox checks covered keyboard use and reflow. Screen reader and physical device checks remain open. |
| 12 | Local assets, external module and stylesheet, restrictive meta CSP and DOM text nodes. No analytics or runtime font downloads. The host must supply both framing headers in the [README](README.md#hosting-requirements). |

## Changes from the boards

The shared accent is `#BD9AFF`. The reference boards use gold. The page keeps the board sizes and uses locally available fonts. The masthead names the x402 facilitator and marks the demo at every width. The example memo includes `x402:v1:nonce=`.

**Continue to wallet** replaces the board's wallet confirmation mockup. The wallet shows the payment and asks the payer to confirm. The page explains what Zcash shields, what the facilitator sees and what the payout makes public. The demo supplies the preview notices. Additional demo scenarios exercise missing handlers, rejected requests and uncertain outcomes.

Payer instructions replace board annotations and internal codes. Both wallet routes remain available when zoom changes the layout. Expiry includes local and UTC dates. The receipt directs payers back to the merchant for access. Recovery uses direct actions and the merchant's support contact.

## Verification

- Node 24.21.0 passed 38 tests with the encoder, including `npm run test:qr`. Without dependencies, 37 pass and the production encoder check skips. Running `npm run test:qr` without the package fails with an explicit dependency error.
- `npm run check` and `npm run build` passed with TypeScript 6.0.3 and esbuild 0.28.2. The isolated check used the upstream [2.0.4 manifest](https://github.com/kazuhikoarase/qrcode-generator/blob/master/js/package.json), [ES module](https://github.com/kazuhikoarase/qrcode-generator/blob/master/js/dist/qrcode.mjs) and [types](https://github.com/kazuhikoarase/qrcode-generator/blob/master/js/dist/qrcode.d.ts). No dependency files or generated assets are committed.
- Firefox ran the bundled demo against local responses for 17 views at 320, 375, 640, 767, 768, 1024 and 1440 CSS pixels. All fit without horizontal overflow. The full and remaining-balance QR paths decoded to their displayed URIs at 320, 640 and 1440. Axe 4.14.0 reported no violations in 40 scans of the views and review dialogs.
- Firefox checks covered keyboard copying with clipboard access denied, Escape, delayed invoice changes, the return after cancellation, missing protocol handlers, and focus after a poll closed help. Local same-origin and cross-origin frames loaded without the two headers and were blocked with them.
- The browser harness and scans are local evidence and are not reproducible from the repository alone. For a manual check, open the demo at 640 CSS pixels, tab to each copy button, press Enter and compare the pasted value with the visible text. Repeat on `?state=UNDERPAID`. Open a review and press Escape to check focus return. With `?wallet=no-handler`, return to the invoice, continue through the browser wallet, then open wallet help during payment detection. On confirmation, check for the dismissal notice and focus on the new heading.

**Still unverified** — npm tarball integrity and a clean `npm ci`, deployed framing headers, live merchant data and support, wallet prompts and cancellation signals, actual settlement, physical wallet scans and screen reader speech.

## Findings

IDs follow each audit's pay-page section. The code review uses numbered items and includes observations that already passed.

### Security

| ID | Status | Evidence |
| --- | --- | --- |
| A-1 | fixed | Only the wallet confirms. A decline or an explicit return after a URI handoff rechecks the invoice. An uncertain outcome still blocks retries. |
| A-2 | fixed | Preview notices come from `hosted/demo.ts`. Tests use both product adapters without those notices. |
| A-3 | not fixed: npm registry metadata is absent from the offline cache | No lockfile or verified install. The README gives the generation and review steps. |
| A-4 | config added, deployed headers unverified | `vercel.json` sets framing headers on all paths. `test/boundaries.test.ts` checks the policy. |
| A-5 | fixed | A button opens review. The URI is separate, copyable text. |
| A-6 | fixed | Display fields have a 128-code-unit limit and reject controls and formatting characters. Mainnet chain labels are refused. Chain enumeration belongs to the server adapter. |
| A-7 | fixed | The HTTPS explorer link displays the parsed host and refuses URL credentials. |
| A-8 | fixed | The Demo badge stays visible at every width. The README separates the demo entry point from production. |
| A-9 | fixed | Both dates are visible. Future expiry is bounded to 2,147,483,647 ms. Local cutoff uses the browser clock and server state is rechecked before handoff. |
| A-10 | fixed | ZIP-321 checks length, alphabet, Bech32m checksum, padding and ordered receiver types, including a 43-byte Orchard receiver. |

### Code review

| ID | Status | Evidence |
| --- | --- | --- |
| 1 | not fixed: the lockfile needs uncached registry metadata | Same gap as security A-3. The README covers `npm ci`. |
| 2 | fixed | Removed the ambient declaration. The production encoder test checks a known URI, module count, finder pattern and SVG geometry. |
| 3 | fixed | Tests independently construct expected amounts and memo bytes, then compare the URI, QR input, clipboard and wallet argument. |
| 4 | fixed | Tests now assert dialog labels, focus and live messages. Browser evidence and its reproducibility limits are recorded above. |
| 5 | fixed | Only supported testnet Unified Addresses containing Orchard pass. Tests reject Sapling-only and transparent recipients. |
| 6 | fixed | The 512-byte bound already precedes the byte spread. Boundary tests cover 512 and 513 bytes. |
| 7 | fixed | The brief table and verification section identify completed and outstanding work. |
| 8 | fixed | The README explicitly identifies the demo entry point and the missing production wiring. |
| 9 | fixed | The wording and system-font checks already passed. |
| 10 | fixed | Exact pins remain tested. The stated tool versions and upstream encoder ran locally. Registry integrity remains open under item 1. |

### Design critique

| ID | Status | Evidence |
| --- | --- | --- |
| A1 | fixed | Demo notices are injected by the host only. |
| A2 | fixed | Review leads to **Continue to wallet** and explains wallet confirmation. |
| A3 | fixed | Progress describes the payment in payer language. Tests include uppercased labels and badges. |
| A4 | fixed | The settled access dialog directs payers back to the merchant and says payment is recorded. |
| A5 | fixed | Closed and failed invoices show `supportContact` or `[merchant support contact]`. |
| A6 | fixed | Expiry includes the local date and time with UTC in brackets. |
| A7 | fixed | A changed invoice closes review with a visible and announced reason, including during the last status check. |
| A8 | fixed | Recovery actions check status or return directly to the invoice. |
| A9 | fixed | A missing browser wallet has no enabled pay button. Other routes remain available. |
| A10 | fixed | The missing-handler message uses a wallet icon. |
| A11 | fixed | Both wallet options and QR remain reachable below and above 48rem. |
| A12 | fixed | The masthead Demo tag is visible on phones. |
| A13 | fixed | The pay-page accent remains `#BD9AFF`. |
| A14 | fixed | A focused heading is excluded from the live message. Actual speech remains unverified. |

### Accessibility

| ID | Status | Evidence |
| --- | --- | --- |
| A1 | fixed | Every QR has the full wrapping URI, a copy button and status feedback. |
| A2 | fixed | Narrow layouts retain browser wallet, QR and protocol access, including after a missing handler. |
| A3 | fixed | Address and memo have keyboard copy buttons and a text-selection fallback. |
| A4 | fixed | The live region is mounted before the first message is written on an animation frame. |
| A5 | fixed | Check status reports an unchanged result only if the view has not changed. |
| A6 | fixed | Checkout owns review, help and receipt dialogs. Replacing their view closes them and moves focus to the heading. |
| A7 | fixed | Focus and the live region no longer repeat the heading. |
| A8 | fixed | Step text includes Done and Next for assistive technology and marks the current step. |
| A9 | fixed | Fields and receipt values use description lists. |
| A10 | fixed | Open in wallet is a dialog button. |
| A11 | fixed | Both payment amounts use the same left-to-right address component. |
| A12 | fixed | Invoice changes and unavailable invoices explain why a dialog closed. |
