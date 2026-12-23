# NoirWallet browser provider for testnet checkout

On 2026-12-22 we reviewed the Zcash declarations and client from
`@noir-wallet/sdk` 2.2.0 (MIT) offline. The pay page uses the injected
provider directly. It installs no SDK and vendors no SDK files.

## Provider and binding

The [adapter](../../pay-page/wallets/noir.ts) looks for `window.noirwallet`
with `isNoirWallet === true` and a callable `zcash.request`. Detection does
not prompt the payer. Connecting gives the page the payer's addresses,
including transparent and shielded addresses. Checkout inspects only the
primary shielded address and stores only a pending marker keyed by invoice
nonce in tab session storage.

| Method | Checkout behavior |
| --- | --- |
| `zcash_requestAccounts` | After **Continue to wallet**, request account approval. The response includes the primary `transparent` and `shielded` addresses. The presence of an `accounts` list is **UNVERIFIED**. |
| `zcash_sendTransaction` | Send one object in `params` with `to`, `amount` (ZEC decimal string, **inferred and UNVERIFIED**), the original `memo` text and `fundingSource: "shielded"`. Reject memos over 512 UTF-8 bytes before dispatch. |

The extension controls the network. The page can neither read nor switch
that setting. Each connection resets the inferred network to unknown.
Only a [decoded testnet Unified Address with an Orchard receiver](../../pay-page/core/unified-address.ts)
establishes testnet. A prefix, a secondary account or the invoice address
cannot establish the payer's network. Otherwise checkout stops with
`WRONG_NETWORK` before sending.

A rejected account request maps to `DECLINED`. After 60 seconds without a
connection, checkout returns to the invoice if still payable. Late approval
cannot initiate a send. A locked wallet can reject a send without a payer
decision. Until the cancellation error is verified, every thrown or rejected
send and every result without a nonblank string txid maps to `UNKNOWN`.

If the deadline timer or a poll notices expiry first while the account
request is pending, checkout shows **Unknown outcome**. It keeps the
marker and ignores a late approval. If account approval arrives after the
deadline but before the timer or poll notices, the pre-send check stops
the request. Checkout removes the marker and, for an unchanged invoice,
shows **Payment window closed**. If storage removal fails, the stale
marker still blocks a retry on reload. Neither path sends a payment.

If a send has started and the invoice still asks for payment, local expiry
shows **Unknown outcome** and keeps the marker even if a txid arrives.
A txid alone cannot prove settlement. The invoice source reports payment
progress.

The [hosted entry](../../pay-page/hosted/production.ts) requires a checkout
with a `data-nonce`. A missing or unreadable provider leaves the ZIP-321 QR
and link available. **Check for NoirWallet** retries detection after late
injection. Checkout checks again on browser wallet review and handoff.
**Open in wallet** uses the validated invoice's testnet network. The page
cannot inspect a URI handler's network, so the payer must check it in the
wallet. Static production pages omit checkout while `HttpInvoiceSource`
is unwired. The demo simulates both routes.

## Deliberately unused

The provider also supports silent account lookup (`zcash_getAccounts`),
balance queries, viewing key export, message signing, events and disconnect.
Checkout needs no background account access, balance, keys or signatures.
It never uses transparent funding, which can link the payer's coins, or
Bonsai funding, which does not support memos. There is no funding fallback.

## UNVERIFIED — manual checks

Offline tests use simulated providers. Record the extension and browser
versions. Use controlled testnet accounts and a fresh invoice for each
check. Never pay the demo QR.

1. **NoirWallet testnet support.** Verify that the extension offers Zcash testnet
   and returns a testnet Orchard address after approval. Verify that a
   mainnet account stops before the send prompt.
2. **Amount unit.** The binding infers ZEC from the string field. Check
   that `"0.0412"` displays as 0.0412 ZEC (4,120,000 zatoshis) before
   approving any test payment. Stop on a mismatch. Verify the received
   amount independently of the fee.
3. **Cancel error shape.** Cancel account access and transaction approval
   separately. Record the rejection type, code and redacted message for
   each. Compare with a locked wallet rejection and check wallet history
   for any broadcast before considering a distinct cancellation outcome.
4. **Injection timing.** Check cold load, reload and delayed extension
   startup. Record when the provider becomes readable. Try **Check for
   NoirWallet** without reloading and verify the QR and link remain usable.
5. **Revoke the site's connection.** Find the site in the extension's
   connected sites list, revoke access and verify that the next connection
   requires fresh approval. Record the steps for the tested version.
6. **ZIP-321 memo handling.** For each wallet and version, try both scanning
   the QR and opening the link. Check the recipient, network, ZEC amount and
   exact invoice memo before confirming. Compare the received memo bytes
   with the invoice on the receiving side.
