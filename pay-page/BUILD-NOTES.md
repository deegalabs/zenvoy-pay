# Pay page first build

| Rule | Implementation and limits |
| --- | --- |
| 1 | One TypeScript package with four source folders, a native checkout element and plain CSS. |
| 2 | Only qrcode-generator 2.0.4 at runtime. TypeScript 6.0.3 and esbuild 0.28.2 are pinned. Node 24 tests need no installed packages. |
| 3 | One wallet contract covers ZIP-321 and a caller-supplied NoirWallet client. Shared tests use fakes. No SDK is installed. |
| 4 | Payout display strings and explorer URL come from the invoice. The server adapter is outside this package. |
| 5 | The checkout polls every two seconds and covers all eight states and the recovery board. The demo simulates both wallets and the source. HTTP throws `not wired yet`. |
| 6 | Integer amounts, unpadded base64url, a 512-byte limit and ZIP 321 examples are tested. The wallet checks the recipient checksum. |
| 7 | The nonce and exact versioned memo are validated before connecting. A changed quote cancels handoff. |
| 8 | Testnet badges and switch instructions accompany payment actions. Mainnet blocks payment. ZIP-321 reports an unknown network. |
| 9 | Settlement includes both identifiers, explorer link, verification command and required viewing-key text. The demo evidence is fictional. |
| 10 | Mobile link and desktop QR share the same URI, including for a remaining balance. Desktop offers browser wallet review. |
| 11 | Keyboard focus, labeled dialogs, status announcements, contrast, reflow and reduced motion were checked. Screen reader and physical device testing remain open. |
| 12 | Local assets, external module and stylesheet, restrictive CSP and DOM text nodes. No analytics or runtime font downloads. |

## Board differences

All eight supplied boards use gold. The brief calls for purple, so the accent is `#BD9AFF` on the v5 surfaces. Type uses locally available fonts at the board sizes.

“Demo” replaces “PLANNED” and “x402 facilitator” replaces the chain-specific masthead. The sample memo now includes `x402:v1:nonce=`. Expiry uses the live demo clock. “Pay with NoirWallet” follows the brief. The QR label describes the encoded sample request. Network notices, shielding and facilitator visibility, simulated payout text and the required evidence explain what the preview shows. The mainnet warning omits the reference to real funds. Board navigation opens local guides or checks status. Loading failures, an invalid invoice, pending handoff and a closed payment window have explicit messages.

## Verification

All 24 Node 24 tests and the TypeScript check passed. Firefox checks used local file responses, seven viewport widths from 320 to 1440 px and 17 views. Automated accessibility scans at both extremes found no violations. Keyboard review, cancellation, expiry, wallet errors and progress to settlement passed.

The pinned encoder was unavailable offline. No install was run. The local, ignored esbuild preview used two QR fixtures. Both rendered codes decoded to their respective wallet links. The normal build with the pinned encoder and live wallet interoperability remain unverified.
