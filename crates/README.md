# crates

| Directory | What it is for | State |
|---|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the invoice states, the settlement trait, the secret file loader and writer, the TLS provider, the checked data directory, the rate | written |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code | written |
| `facilitator` | the service: invoices, verification, serve once, the payout queue | the command `check`, for the settler key, the BSC node and the contract; the database, merchants and issuing an invoice as a library, with no command or API yet |
| `zcash-watch` | view-only Zcash scanning and memo reading | a library: the wallet database, the lightwalletd client, a sync step that checks blocks before they are scanned, viewing key files and reading what one transaction pays; nothing in the service calls it yet. See [`zcash-watch/README.md`](zcash-watch/README.md) |
| `merchant-client` | canonical bytes of the request digest and of the API MAC, and the decoder of the API key file | written; `merchant init` decodes the key with it |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` | `merchant init` writes the configuration and the key file (mode 0600; the key is read from standard input and never printed from there, and `merchant --help` names the arguments an error prints); `serve` is not written yet |
| `verify-evidence` | checks a published payment against its settlement | prints "not implemented yet" |

`bsc-settle` is EVM-generic: its encoding, signing and calls hold nothing that only BSC has. Another EVM test
network that takes legacy transactions and supports the `cancun` EVM version needs a new decision record and:

- its values in `pay_core::params`, which holds one network today;
- its chain id in the two lists of allowed chains, in the adapter and in `contracts/script/TestnetOnly.sol`. They
  are in the code on purpose, and hold only BSC testnet and a local development node;
- a check of the gas limits and of the gas price ceiling;
- the same contract, deployed there.

The adapter trusts the latest block, which is acceptable only on a test network. A main network also needs a rule
for how many blocks to wait.
