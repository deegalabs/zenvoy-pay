# Pay page build and audit fixes

## Checkout reminders and payment checks

All 4 new tests failed when I removed the rule each one checks. Clearing a request deleted a replacement marker. Keeping only the latest wall clock cutoff left payment open after sleep. For both changed terms and a backward state, clearing the marker after the last read failed the test. Each test also failed when I let the wallet send or skipped the check for that change. I restored each file after each run.

Node 24.21.0 and npm 11.19.0 passed `npm test` (10 files including the shop helper), `npm run check`, `npm run build` and `npm run test:qr` (1 file). Running the tests in one process counted 255 passes, including 155 checkout tests and 4 QR tests, with no failures or skips. Production grew to 83,293 bytes and the demo to 79,669 bytes, up 179 bytes each.

The tests simulated browser tabs, storage, sleep and wallet calls. The sandbox denied a loopback port, so the local HTTP test used paired streams. I did not test a live shop or send a payment.

## Fourth run on the invoice page

All 22 new tests failed an assertion when I removed or changed the rule they check. I restored each file after each change and ran the tests again. All passed.

| Test | Change that made it fail |
| --- | --- |
| Hosted path and query (2) | Removed each guard separately. A valid fragment started checkout on the wrong path or with a query. |
| Build flag | Forced development mode in the build and then separately in the entry. Production accepted `http://localhost`. |
| Fragment change | Dropped the reload from the `hashchange` handler. |
| Valid hosted link | Left the shop, shop ID or nonce out of the call to `start`, one at a time. |
| Fractional times (2) | Skipped the raw number check for each time in turn. JSON rounded the fraction away and the read succeeded. |
| Restart | Kept the failure count on `start()`. The next retry missed the first retry time. |
| Empty answer | Kept the longer wait after `none`. |
| Removed checkout | Dropped the connection check. A queued poll made another read. |
| Recovery | Stopped passing the registered support email to the recovery screen. |
| Target bytes (3) | Allowed a space, bytes above visible ASCII or a backslash, one at a time. |
| Testnet timeout | Changed the page limit to 301. The test read 300 from `TESTNET.invoice.max_timeout_secs` in Rust. |
| Review reasons | Removed `underpaid` from the type, then tried an extra reason. Both differed from the shared table. |
| Shop origin | Allowed a bracketed host again. The registry accepted `https://[::1]`. |
| Repeated ID, origin, address and name (4) | Skipped each duplicate check in turn. Comparing names with case also failed the name test. |
| Outer spaces | Dropped the existing trim check. A repeated name with a trailing space passed. |

The shop list uses pairs so repeated IDs reach validation. The hosted tests add a shop in memory and run the built script with a small stand-in for the browser. The shipped list stays empty. The policy test still checks repeated origins using a map. Removing origin deduplication failed that test. The link tests keep percent escapes intact. Allowing raw spaces or non-ASCII also failed the checkout test for bad links.

### Local checks

Node 24.21.0 and npm 11.19.0 passed `npm test` (10 files including the shop helper), `npm run check`, `npm run build` and `npm run test:qr` (1 file). Counting tests in one process gave 251 passes with no failures or skips, including 4 QR tests. Production grew from 82,790 to 83,114 bytes (+324). The demo grew from 79,448 to 79,490 bytes (+42).

The sandbox denied a loopback port, so the local HTTP test used its stream pair. I did not test a live shop, a browser deployment or a payment with a real wallet.

## Checks before asking for payment

The baseline was `b78556f`. The [page rules](spec/v1.md#reading-and-paying) cover the final read, shared marker and countdown. The review read still cancels when the page hides. After the wallet reports its network, a new read replaces any unfinished poll. A failed final read leaves a notice visible on return. If the invoice has closed by then, payment stays closed.

The earlier spec left the marker format open. The page hashes the shop ID, a colon and the nonce as UTF-8 and uses lowercase hex after `zenvoy:pending:`. The demo uses an empty shop ID. The value is the write time in milliseconds. Cleanup runs on checkout start.

### Tests with a rule removed in this run

All 18 new tests failed with their rule removed. The final set of 35 separate checks also covered the updated HTTP time, header and payment screen tests. Each change caused an assertion failure. After each run the changed file was restored and checked against its saved contents.

| Test | Temporary change |
| --- | --- |
| Hidden connection with `SEEN`, offline, timeout, cancellation or a payable invoice (five tests) | Skipped the new read in each test. Also blocked the hidden read, treated cancellation as success, kept the marker, removed the notice, dropped it on return or extended the timeout. |
| Unfinished poll during network detection | Joined the earlier poll. |
| Timeout after the payment window closes | Left the unknown outcome in place after the read timed out. |
| Final check and wallet call in the same turn | Removed the last check or added an asynchronous wait before the call. |
| Another tab after closing the first | Used session storage, included the nonce in the key, changed the prefix or wrote the wrong time. |
| Another tab already in review | Removed the storage listener or ignored the event. |
| Marker written during review | Skipped the lookup just before writing. |
| Waiting for the marker lookup | Let the invoice render before the lookup finished. |
| Marker lifetime and cleanup | Kept entries at 24 hours, accepted invalid or future times as expired, or skipped removal. |
| Missing hashing or storage | Allowed payment after a lookup error. |
| Delayed answer and HTTP request time | Sampled the clocks on arrival in each test. |
| Repeated server time | Reset the cutoff on each sample. |
| Sleep and a backward wall clock | Ignored the wall clock. |
| Malformed `SETTLED` challenge followed by `CREATED` | Dropped the closing state. |
| Vercel headers and payment options | Removed the opener policy or the order reminder. |

### Local verification

Node 24.21.0 and npm 11.19.0 passed `npm test` (9 files including the shop helper), `npm run check`, `npm run build` and `npm run test:qr` (1 file). Running the test files together in one process counted 229 passes, including 147 checkout and 4 QR tests, with no failures or skips. Production grew from 80,045 to 82,790 bytes (+2,745). The demo grew from 76,765 to 79,448 bytes (+2,683).

The HTTP timing test now checks both clocks at request start. The clock fixtures use those same units. Marker tests check local storage, hashed keys and timestamps. Wallet and demo tests pass the new read callback. The header and payment screen tests also check the opener policy and order reminder. No tests were removed.

The checkout tests use fake clocks, a recording DOM and simulated storage events. Node Web Crypto also produced the expected keys in a separate check. The sandbox denied loopback binding, so the local HTTP test used paired streams. No actual browser tabs, device sleep, live shop, real wallet, deployed headers or on-chain payment were tested.

## Polling and receipt

The baseline was `594f40b`. The [page rules](spec/v1.md#polling) describe the waits. A failed read doubles the wait from the last known state, up to 30 seconds. A valid answer, including `none`, resets it. Hiding the page cancels the current read. A cancelled final check cannot start a wallet request. The countdown runs separately and catches up on return before the shop answers.

Node 24.21.0 and npm 11.19.0 passed `npm test` (9 files, including the shop helper), `npm run check`, `npm run build` and `npm run test:qr` (1 file). Running each `test/*.test.ts` file directly counted 211 passing tests, including 130 checkout tests and 4 QR tests. None failed or skipped. The uncompressed production bundle went from 79,553 to 80,045 bytes, up 492. The demo went from 76,322 to 76,765 bytes, up 443.

The timing tests use a fake clock and the recording DOM. The sandbox denied a loopback port, so the local HTTP test used its stream pair. This run did not check a real browser, background tab throttling, a live shop, a real wallet or an on chain payout.

### Tests with a rule removed in this run

Each of the 11 new tests in `test/checkout.test.ts` failed with its rule removed or a forbidden value added. The last row covers updated source tests in `test/http.test.ts`. Each of the 31 changes was made separately. The selected test failed an assertion each time. The file was restored and checked against its original contents before the next change.

| Test | Temporary changes that made it fail |
| --- | --- |
| CREATED through SETTLED | Changed the 3 second wait to 2 and the 10 second wait to 3. Removed the nonce or invoiceKey. Moved the explorer link outside the details. Put the shop evidence claim back. Removed the viewing key sentence. |
| Receipt without a payout transaction | Added an empty payout transaction field. |
| Empty, partial, review, payout and final reads | Shortened the 30 second wait to 10. Removed the shared final state check. |
| 503, HTML, bad JSON and oversized JSON | Made a missing answer invalid. Removed the content type check. Doubled the size limit. |
| Failed reads and recovery | Removed doubling, raised the cap to 60 seconds or removed the reset after a good answer. |
| Check status during a slow read | Started a second read or left the previous wait running. |
| Hidden page and stalled return | Allowed a read while hidden. Skipped the clock update on return. Removed the read timeout. |
| Hiding during the last wallet check | Left the read active or let a cancelled check authorize the wallet. |
| Removing checkout | Left the visibility listener attached or skipped cancellation of the read. |
| Zcash transaction ID | Restored the request to keep the ID in wallet help. Printed the wallet result in status feedback. |
| Equal and excess credit | Removed the zero floor from the difference in `core/invoice.ts`. |
| Source rejection of 503, 201 and wrong content type | Removed the status check, allowed all success statuses or removed the content type check. |

## Shop invoice reads

The [page rules](spec/v1.md) link to the shared protocol. The root uses the shop proxy only for a valid link and a registered shop. The shipped registry is empty. Build and serve `dist/`. The build adds `connect-src` to the early HTML policy from the same registry as the checkout. The header keeps the fixed rules and framing protection. The HTML policy keeps `default-src 'none'`. Putting that default in a second policy without a shop list would block every read.

The size test limits the uncompressed, whitespace-minified production bundle to 100 KiB. The build prints the size of each bundle. The simulator stays in the demo bundle. The licence check runs offline. The separate `npm run audit:deps` needs registry access.

The checkout reads the shared state table. Tests walk all 100 state pairs. A Node HTTP server also sends all ten states to the production checkout in the recording DOM. The test uses loopback when available. Here the sandbox denied binding a port, so the HTTP client and server exchanged bytes through a pair of streams. Browser CORS, live shops, deployed headers, real wallets and on-chain payments remain untested in this run.

A temporary build with one HTTPS shop loaded a receipt in the recording DOM. The production build rejected a loopback HTTP shop. The development build accepted it and loaded the same receipt. In both working builds the origin in the built policy matched the one the bundle contacted. The final build restored the empty registry.

### Tests with a rule removed

Each of the 55 temporary edits below caused the named check to fail. Each edit was restored before the next one. Line numbers refer to this version. For a rule that forbids a value, some tests add that value instead.

| File and line | Temporary change | Test that failed |
| --- | --- | --- |
| `core/registry.ts` 18 | Removed the development check on HTTP. | Registry origins |
| `build.mjs` 8 | Replaced the origin from each shop with one fixed origin. | Vercel and HTML policy comparison with two distinct shop origins |
| `core/page-address.ts` 11, 14 | Allowed three parts, then five. Removed the shop lookup check and the nonce check separately. | Unlisted shops and bad links, including empty parts |
| `core/page-address.ts` 5, 19–21 | Allowed 8193 bytes, noncanonical base64url, invalid UTF-8 or a second slash. | Bad links keep the unavailable screen |
| `core/invoice.ts` 52 | Changed the nonce limits to allow 0 or 65, reject 1, 22 or 64, or accept `!`. | Page address nonce boundaries |
| `core/invoice-source.ts` 79–81 | Removed each check for nonce, network, scheme, asset or pinned address in turn. | Shop substitution and exact challenge tests |
| `core/invoice-source.ts` 23, 38, 45, 49, 70 | Allowed unknown challenge fields, lists, repeated fields, rounded fractions or broken UTF-8. | Exact answer fields and invalid UTF-8 |
| `core/invoice-source.ts` 64 | Converted decimal strings through Number. | Exact large amounts |
| `ui/checkout.ts` 38–40 | Removed the amount, invoice key and payout amount comparisons separately. | Changed terms after an outage and failed HTTP read |
| `core/invoice-source.ts` 86 | Dropped the closing state on a bad review. | Malformed review still ends payment |
| `core/invoice.ts` 92 and `ui/checkout.ts` 192 | Used wall time, ignored elapsed time or skipped the new server sample. | Wrong wall clock and open review |
| `ui/checkout.ts` 175 and `core/invoice.ts` 77 | Restored the old falling balance rule or rejected zero, equal or excess credit. | Balance follows each read |
| `core/invoice.ts` 102 and `ui/status.ts` 84 | Asked for the full amount, removed the zero floor or removed the checking message. | Balance follows each read |
| `core/invoice-source.ts` 110, 17, 31 | Removed the status or media type check, doubled the size limit or parsed only through the last brace. | 503, wrong media type, oversized stream and malformed JSON |
| `core/invoice-source.ts` 134–135, 140 | Removed caller cancellation, timeout cancellation or credential omission. | Caller abort, timeout and recorded request options |
| `core/invoice-source.ts` 139 | Added `Zenvoy-Mac`, `Zenvoy-Key-Id` or a dummy 64-hex key to the headers. | Both the recorded HTTP requests and the built bundles caught each addition |
| `core/invoice-source.ts` 73 | Refused `FAILED_PAYOUT`. | Local HTTP shop covers every shared state |

## Earlier checks

The following reports record earlier runs. Their test counts and browser observations apply to the versions tested then.

## Round 6

Work began at `a1ab8df` on `zv/ui-pay-page-build`.

| Item | Behavior and verification |
| --- | --- |
| 1 | The checkout stops on backward status even after missing and failed reads. Tests check the warning and absence of payment controls and QR codes. |
| 2 | The root and `production.html` load the production entry. Only `demo.html` runs the simulator and its title retains the Demo label. |
| 3 | When terms change during an uncertain handoff the wallet warning remains alongside the change notice. The screen offers neither reload nor retry. |
| 4 | The initial deadline stays fixed. Server time and elapsed time control payment. Credited zatoshis can decrease. Timed and interrupted polling tests cover these cases. |
| 5 | The testnet profile limits names, contact, denomination and receipt keys. Only a canonical BSC testnet transaction URL becomes a link. |
| 6 | Regression tests cover stale buttons, empty wallet results, partial payments, first-quote retention, address prefixes, receiver combinations, display text, referrer policy and invoice types. |
| 7 | Boundary tests check the built page policies, fixed headers and both bundles. |
| 8 | Vercel and the pay-page pull request workflow use `npm ci`. Local npm settings disable dependency scripts and save exact versions. Tests pin TypeScript and jsQR. |
| 9 | The README names the hosted paths and storage limits. The receipt and payout text identify BSC testnet. |
| 10 | The [invoice profile](spec/v1.md) links to the shared state table and answer format. |
| 11 | A session marker keyed by shop and nonce blocks retries after same-tab reload. Storage write failure prevents dispatch. The original quote itself lives only in memory. |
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
| 3 | Fixed | `test/demo.test.ts` checks fixed scenarios and query overrides. Checkout and boundary tests cover demo-only issue previews, visible labels and the wallet binding in the production bundle. |
| 4 | Fixed | The receipt builds a link on `testnet.bscscan.com` only from a valid payout hash. It also works with no hash. |
| 5 | config added, deployed headers unverified | `test/boundaries.test.ts` checks the page policy and `vercel.json` for frame-ancestors, framing denial, no referrer, nosniff and restricted permissions. |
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
- Live merchant invoices, support contacts and settlement evidence.

## Earlier audit context

The four earlier audits covered `df726aa`. The summary below includes later changes where the behavior has evolved.

## Brief

| Rule | Implementation and limits |
| --- | --- |
| 1 | One TypeScript package with four source folders, a native checkout element and plain CSS. |
| 2 | The only runtime dependency is qrcode-generator 2.0.4. TypeScript 6.0.3 and esbuild 0.28.2 are pinned. The lockfile also pins jsQR 1.4.0 for tests. |
| 3 | ZIP-321 and the injected NoirWallet adapter share a wallet contract. Hosted checkout detects `window.noirwallet` and calls its Zcash provider directly. Tests simulate provider requests. See the [binding and manual checks](../docs/spikes/2026-12-22-noirwallet-sdk.md). |
| 4 | Only BSC testnet payouts and the approved testnet explorer are supported. |
| 5 | The checkout follows the [polling rules](spec/v1.md#polling) for each state and covers all shared states and recovery screens. The demo simulates both wallets and the source. |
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
| A-8 | fixed | The Demo badge stays visible on `/demo.html`. Only a listed shop and valid root link can start checkout. |
| A-9 | fixed | Both dates are visible. Future expiry is bounded to 2,147,483,647 ms. The timer uses the server sample and elapsed time. The checkout checks server state before handoff. |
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
| 8 | fixed | The README explicitly identifies the demo entry point and the shop registry and production link. |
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
