# Security

Zenvoy Pay runs on Zcash testnet and BSC testnet only. It has not been audited by a third party.

## Reporting a vulnerability

Do not open a public issue, pull request or discussion. Write to security@deegalabs.com with
`[security]` in the subject, and encrypt the details with [our PGP key](https://www.deegalabs.com/.well-known/pgp-key.txt), fingerprint
`E266 E6A9 3F09 1314 EDFC  AD07 B51B FE1A C8C2 B361`. Without PGP, say only what is affected and ask for another
channel.

When this repository's Security tab shows "Report a vulnerability", you can use that form instead.

We acknowledge a report within 72 hours, as for [every DeegaLabs repository](https://www.deegalabs.com/security).
Never send a private key or a seed.

## Scope

What is on the `main` branch in `crates/`, `contracts/`, `pay-page/`, `spec/` and `deploy/`, the workflows and
scripts in `.github/`, and the contracts deployed on BSC testnet. There is no release yet. Code under `spikes/` is
throwaway and is not part of the product.
