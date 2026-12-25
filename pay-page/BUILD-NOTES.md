# Pay page build and audit fixes

## Shared rules

This section replaces what the older rounds below say about eight states, a transition table in the page's profile and a local cutoff that closes the invoice.

- The page imports `spec/vectors/states.json`. Tests walk every pair of states against it.
- At the cutoff the page withdraws payment and keeps polling. Only the facilitator reports a final state.
- UNDER_REVIEW and PAYOUT_MISMATCH have views. The first shows the reason, the transaction ids and the amount received.
- `test/vectors.test.ts` reads the deadline, memo and invoice key vectors that the Rust and contract tests use.
- `npm test` checks locked dependencies for MIT or Apache-2.0 licences offline. `npm run audit:deps` runs `npm audit --audit-level=high` and requires registry access.

## Production bundle size

The 100 KiB limit applies to the whitespace-minified `hosted/assets/production.js` before compression. With esbuild 0.28.2, the NoirWallet build measured 75,286 bytes (73.5 KiB) with `--minify-whitespace` and 106,571 bytes (104.1 KiB) without it.

## Round 6

Work began at `a1ab8df` on `zv/ui-pay-page-build`.

| Item | Behavior and verification |
| --- | --- |
| 1 | The checkout stops on backward status even after missing and failed reads. Tests check the warning and absence of payment controls and QR codes. |
| 2 | The root and `production.html` load the disabled entry. Only `demo.html` runs the simulator and its title retains the Demo label. |
| 3 | When terms change during an uncertain handoff the wallet warning remains alongside the change notice. The screen offers neither reload nor retry. |
| 4 | The initial deadline stays fixed, local cutoff closes payment and credited zatoshis cannot decrease. Timed and interrupted polling tests cover these cases. |
| 5 | The testnet profile limits names, contact, denomination and receipt keys. Only a canonical BSC testnet transaction URL becomes a link. |
| 6 | Regression tests cover stale buttons, empty wallet results, partial payments, first-quote retention, address prefixes, receiver combinations, display text, referrer policy and invoice types. |
| 7 | Boundary tests compare all three HTML policies to the configured headers and require both entry points in the build. |
| 8 | Vercel and the pay-page pull request workflow use `npm ci`. Local npm settings disable dependency scripts and save exact versions. Tests pin TypeScript and jsQR. |
| 9 | The README names the hosted paths and storage limits. The receipt and payout text identify BSC testnet. |
| 10 | The [invoice profile](spec/v1.md) defines decoded fields, deadlines and receipt identifiers. Tests exercise all 64 state pairs against its transition table. |
| 11 | A session marker keyed by nonce blocks retries after same-tab reload. Storage write failure prevents dispatch. The original quote itself lives only in memory. |
| 12 | A fake clock advances through the deadline during wallet network detection while the reviewed invoice stays current. The wallet receives no payment call. |

### Local verification

Node 24.21.0 and npm 11.19.0 passed `npm ci` with a fresh temporary cache, `npm test` (76 passed), `npm run check`, `npm run build` and `npm run test:qr` (4 passed). Controlled changes in a disposable copy exercised existing guards before the passing runs.

Firefox at 375 CSS pixels loaded the bundles from a local server applying the configured headers. Checkout stayed disabled with query parameters on both production paths. The labelled demo receipt fit the viewport and a simulated unknown result survived reload without payment controls. The browser harness was temporary. Hosted CI, deployed headers, live invoices, real wallets, physical devices and spoken output remain unverified.

## Round 4

These changes start at `8fb73dd` on `zv/ui-pay-page-build`. Round 6 moved the demo to `/demo.html` and made the disabled entry the root.

| Item | Status | Evidence |
| --- | --- | --- |
| 1 | Fixed | `test/checkout.test.ts` sends stale payable states, errors and the opposite final state after both SETTLED and EXPIRED. Neither screen reopens payment. |
| 2 | Fixed | Checkout tests change address, amounts, networks and merchant details across reads, including after outages and during wallet connection. The original QR disappears and the payer is directed to the merchant. |
| 3 | Fixed | `test/demo.test.ts` checks fixed scenarios and query overrides. Checkout and boundary tests cover demo-only issue previews, visible labels and the wallet binding in the production bundle. The static pages omit checkout while the invoice service is unwired. |
| 4 | Fixed | Checkout tests allow HTTPS on `testnet.bscscan.com` for BNB Smart Chain testnet and suppress other hosts, credentials, custom ports and malformed URLs while preserving the receipt. |
| 5 | config added, deployed headers unverified | `test/boundaries.test.ts` checks `vercel.json` on all paths for the page CSP plus frame-ancestors, framing denial, no referrer, nosniff and restricted permissions. |
| 6 | Fixed | The settlement test requires merchant evidence guidance and omits the unfinished verification command. |
| 7 | Fixed | `test/wallets.test.ts` verifies the Zcash and BSC testnet allowlist, exact network names and blocked unknown networks for both wallet routes. |
| 8 | Fixed | Wallet tests reject bidi controls, zero-width characters, invisible fillers and variation selectors in merchant and support fields. |
| 9 | Fixed | A timed checkout test stalls a read for 10 seconds, checks QR removal and retry, then delivers a late result that must be ignored. |
| 10 | Fixed | `test/qr.test.ts` decodes both production paths and checks orientation. Checkout tests cover local and UTC expiry and the review balance. ZIP-321 tests isolate embedded address prefix and padding errors. |
| 11 | Fixed | `package-lock.json` has 30 public npm packages with SHA-512 integrity. The boundary test checks registry, hashes and the Node 24 minimum. The clean install and all four scripts passed. |
| 12 | Fixed | A boundary test rejects the Desktop annotation. Removed unused icons, styles, classes and the obsolete QR skip path. |

### Verification

Node 24.21.0 and npm 11.19.0 passed `npm ci` with a fresh cache, `npm test` (56 passed, zero skipped), `npm run check`, `npm run build` (demo and production) and `npm run test:qr` (4 passed). npm warned that esbuild's postinstall script lacks an explicit allowScripts entry. The build succeeded.

The new regression tests failed before their fixes. For existing behavior in item 10, temporary changes confirmed failures for a wrong amount, a transposed QR, a disabled expiry timer, incorrect status dates, a full-amount balance review and a missing padding check. These changes were reverted before the passing run.

### Still unverified

- Real wallet detection, network reporting, prompts, cancellation and payment handoff.
- Deployed headers and framing behavior on the live host.
- Physical devices, camera scans and screen reader speech.
- Live merchant invoices, support contacts and settlement evidence. The HTTP source remains a stub.

## Earlier audit context

The four earlier audits covered `df726aa`. The summary below includes later changes where the behavior has evolved.

## Brief

| Rule | Implementation and limits |
| --- | --- |
| 1 | One TypeScript package with four source folders, a native checkout element and plain CSS. |
| 2 | The only runtime dependency is qrcode-generator 2.0.4. TypeScript 6.0.3 and esbuild 0.28.2 are pinned. The lockfile also pins jsQR 1.4.0 for tests. |
| 3 | ZIP-321 and the injected NoirWallet adapter share a wallet contract. Hosted checkout detects `window.noirwallet` and calls its Zcash provider directly. Tests simulate provider requests. See the [binding and manual checks](../docs/spikes/2026-12-22-noirwallet-sdk.md). |
| 4 | Only BSC testnet payouts and the approved testnet explorer are supported. |
| 5 | The checkout polls every two seconds and covers eight states and the recovery screens. The demo simulates both wallets and the source. HTTP still throws `not wired yet`. |
| 6 | ZIP-321 tests cover integer amounts, unpadded base64url and the 512-byte memo limit. The page checks the testnet Unified Address checksum and receiver list. The wallet validates the receiver key. |
| 7 | The nonce and exact versioned memo are checked before connecting. A changed quote stops the handoff. |
| 8 | Payment controls carry testnet badges and switch instructions. NoirWallet requires a testnet Orchard account. Hosted and demo ZIP-321 handoffs use the validated invoice network. Payers must verify testnet in the receiving wallet. |
| 9 | Settlement includes both identifiers, an optional allowlisted explorer link, merchant evidence guidance and required viewing-key text. Demo evidence is simulated. |
| 10 | Both routes, QR and copy controls work at all tested widths for the full amount and remaining balance. Scanning or pasting the URI in a wallet skips page review. Page buttons open review first. |
| 11 | Node tests cover announcements, focus and labels. Firefox checks covered keyboard use and reflow. Screen reader and physical device checks remain open. |
| 12 | Local assets, external module and stylesheet, restrictive meta CSP and DOM text nodes. No analytics or runtime font downloads. The [hosting instructions](README.md#hosting-requirements) cover the Vercel configuration. |

## Changes from the boards

The checkout originally used a different accent from the gold reference boards. It now uses `#F4B728` so the site and checkout share one brand color. The page keeps the board sizes and uses locally available fonts. The masthead now names ZenvoyPay in place of the x402 facilitator label and marks the demo at every width. The example memo includes `x402:v1:nonce=`.

**Continue to wallet** replaces the board's wallet confirmation mockup. The wallet shows the payment and asks the payer to confirm. The page explains what Zcash shields, what the facilitator sees and what the payout makes public. The demo supplies the preview notices. Additional demo scenarios exercise missing handlers, rejected requests and uncertain outcomes.

Payer instructions replace board annotations and internal codes. Both wallet routes remain available when zoom changes the layout. Expiry includes local and UTC dates. The receipt directs payers back to the merchant for access. Recovery uses direct actions and the merchant's support contact.

## Earlier browser checks

These checks predate round 4 and were not repeated in this run.

- Firefox ran the bundled demo against local responses for 17 views at 320, 375, 640, 767, 768, 1024 and 1440 CSS pixels. All fit without horizontal overflow. The full and remaining-balance QR paths decoded to their displayed URIs at 320, 640 and 1440. Axe 4.14.0 reported no violations in 40 scans of the views and review dialogs.
- Firefox checks covered keyboard copying with clipboard access denied, Escape, delayed invoice changes, the return after cancellation, missing protocol handlers, and focus after a poll closed help. Local same-origin and cross-origin frames loaded without the two headers and were blocked with them.
- The browser harness and scans are local evidence and are not reproducible from the repository alone. For a manual check, open the demo at 640 CSS pixels, tab to each copy button, press Enter and compare the pasted value with the visible text. Repeat on `?state=UNDERPAID`. Open a review and press Escape to check focus return. With `?wallet=no-handler`, return to the invoice, continue through the browser wallet, then open wallet help during payment detection. On confirmation, check for the dismissal notice and focus on the new heading.

## Findings

IDs follow each audit's pay-page section. The code review uses numbered items and includes observations that already passed.

### Security

| ID | Status | Evidence |
| --- | --- | --- |
| A-1 | fixed | Only the wallet confirms. A decline or an explicit return after a URI handoff rechecks the invoice. An uncertain outcome still blocks retries. |
| A-2 | fixed | Preview notices come from `hosted/demo.ts`. Tests use both product adapters without those notices. |
| A-3 | fixed | Round 4 item 11 records the public lockfile and clean install. |
| A-4 | config added, deployed headers unverified | `vercel.json` sets framing headers on all paths. `test/boundaries.test.ts` checks the policy. |
| A-5 | fixed | A button opens review. The URI is separate, copyable text. |
| A-6 | fixed | Display fields have a 128-code-unit limit and reject controls and formatting characters. Mainnet chain labels are refused. The checkout enforces both testnet identifiers. |
| A-7 | fixed | Only HTTPS transaction links on `testnet.bscscan.com` with a lowercase 32-byte hex hash are shown. |
| A-8 | fixed | The Demo badge stays visible on `/demo.html`. The root and `/production.html` both disable payments. |
| A-9 | fixed | Both dates are visible. Future expiry is bounded to 2,147,483,647 ms. Local cutoff uses the browser clock and server state is rechecked before handoff. |
| A-10 | fixed | ZIP-321 checks length, alphabet, Bech32m checksum, padding and ordered receiver types, including a 43-byte Orchard receiver. |

### Code review

| ID | Status | Evidence |
| --- | --- | --- |
| 1 | fixed | See round 4 item 11 and security A-3. |
| 2 | fixed | Removed the ambient declaration. The production encoder test decodes both payment amounts and checks SVG module orientation. |
| 3 | fixed | Tests independently construct expected amounts and memo bytes, then compare the URI, QR input, clipboard and wallet argument. |
| 4 | fixed | Tests now assert dialog labels, focus and live messages. Browser evidence and its reproducibility limits are recorded above. |
| 5 | fixed | Only supported testnet Unified Addresses containing Orchard pass. Tests reject Sapling-only and transparent recipients. |
| 6 | fixed | The 512-byte bound already precedes the byte spread. Boundary tests cover 512 and 513 bytes. |
| 7 | fixed | The brief table and verification section identify completed and outstanding work. |
| 8 | fixed | The README explicitly identifies the demo entry point and the missing production wiring. |
| 9 | fixed | The wording and system-font checks already passed. |
| 10 | fixed | Exact pins remain tested. The stated tool versions and upstream encoder ran locally. The clean install used the public registry lockfile. |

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
| A9 | fixed | A missing browser wallet offers a detection retry. The QR and payment link remain available. |
| A10 | fixed | The missing-handler message uses a wallet icon. |
| A11 | fixed | Both wallet options and QR remain reachable below and above 48rem. |
| A12 | fixed | The masthead Demo tag is visible on phones. |
| A13 | fixed | This review retained the original accent. The checkout later adopted `#F4B728` to share one brand color with the site. |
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
