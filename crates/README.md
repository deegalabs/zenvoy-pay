# crates

| Directory | What lives there |
|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the settlement trait, the secret file loader, the TLS provider |
| `facilitator` | the service: invoices, verification, serve once, the payout queue |
| `zcash-watch` | view-only Zcash scanning and memo reading |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code |
| `merchant-client` | canonical bytes of the request digest and of the API MAC |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` |
| `verify-evidence` | checks a published payment against its settlement |
