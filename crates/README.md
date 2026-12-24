# crates

| Directory | What it is for | State |
|---|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the invoice states, the settlement trait, the secret file loader, the TLS provider, the checked data directory, the rate, the memo of a payment | written |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code | written |
| `facilitator` | the service: invoices, verification, serve once, the payout queue | the command `check`, for the settler key, the BSC node and the contract; the database, merchants, issuing an invoice, and the watcher that syncs the wallet and moves invoices by what it found, as a library, with no command or API yet |
| `zcash-watch` | view-only Zcash scanning and memo reading | a library: the wallet database, the lightwalletd client, a sync step that checks blocks before they are scanned, viewing key files and reading what one transaction pays; the watcher of `facilitator` calls it, and no command runs that yet. See [`zcash-watch/README.md`](zcash-watch/README.md) |
| `merchant-client` | canonical bytes of the request digest and of the API MAC | written; nothing calls it yet |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` | prints "not implemented yet" |
| `verify-evidence` | checks a published payment against its settlement | prints "not implemented yet" |

Known limits of the watcher in `facilitator`:

- Only one watcher may run on a database at a time. Nothing enforces that yet: the command that starts it has to.
- `CONFIRMED` rests on what one chain source answers. A payout needs a second source that says the same first.

`bsc-settle` is EVM-generic: its encoding, signing and calls hold nothing that only BSC has. Another EVM test
network that takes legacy transactions and supports the `cancun` EVM version needs a new decision record and:

- its values in `pay_core::params`, which holds one network today;
- its chain id in the two lists of allowed chains, in the adapter and in `contracts/script/TestnetOnly.sol`. They
  are in the code on purpose, and hold only BSC testnet and a local development node;
- a check of the gas limits and of the gas price ceiling;
- the same contract, deployed there.

The adapter trusts the latest block, which is acceptable only on a test network. A main network also needs a rule
for how many blocks to wait.
