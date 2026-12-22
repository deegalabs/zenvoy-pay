# crates

| Directory | What it is for | State |
|---|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the settlement trait, the secret file loader, the TLS provider | written |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code | written |
| `facilitator` | the service: invoices, verification, serve once, the payout queue | only the command `check`, for the settler key, the BSC node and the contract; it is refused while `pay_core::params` names no contract |
| `zcash-watch` | view-only Zcash scanning and memo reading | empty |
| `merchant-client` | canonical bytes of the request digest and of the API MAC | empty |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` | prints "not implemented yet" |
| `verify-evidence` | checks a published payment against its settlement | prints "not implemented yet" |

`bsc-settle` is EVM-generic: its encoding, signing and calls hold nothing that only BSC has. Another EVM chain
that takes legacy transactions needs the same contract deployed there, its values in `pay_core::params`, its
chain id in the adapter's list of allowed chains, and a check of the gas limits. That list is in the code on
purpose, and today it holds only BSC testnet and a local development node.
