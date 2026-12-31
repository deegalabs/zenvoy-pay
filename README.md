# Zenvoy Pay

An x402 facilitator: a merchant on BNB Chain takes a shielded ZEC payment and is paid in a mock token.
Zcash testnet and BSC testnet only.

**Status: foundations, testnet only. Not audited by a third party.** The rules, the pins, the checks and the
settlement contract are here. The command `facilitator serve` runs the service that takes payments ([how to run
it](crates/facilitator/README.md#running-the-service)). It was run only in tests, with a chain and a contract that the
tests make: no payment on a public network went through it yet. The other commands of `facilitator` are `check`,
`restored`, which is run after a restore of the database, `refused-invoices`, which shows what that refused,
`clock-reset`, which is run after its clock was ahead, `invoice`, which tells what became of one invoice,
`import-accounts`, which puts the viewing keys into the wallet, and `merchant`, which registers a shop or gives it a new
API key ([state of each crate](crates/README.md)). The [pay page](pay-page/README.md) reads invoices from a registered
shop on testnet only. No shop is registered yet. No one has tested a payment through the page with a real wallet.

The watcher of the service can confirm a payment without a proof from the buyer. This is the rule that the payout worker
follows ([rule F4](spec/v1.md#1-rules-and-owners)):

> A payment made in time is settled to the merchant even if nobody presents it; it is not served after the nonce's lifetime ends.

- [`spec/v1.md`](spec/v1.md): the rules, who enforces each one, and the parameters.
- [`docs/adr/0001-scope.md`](docs/adr/0001-scope.md): scope, rejected options and trade-offs (Proposed).
  See [one address per merchant](docs/adr/0001-scope.md#one-address-per-merchant).

## Who is trusted

Outside inputs and keys. What a merchant trusts the service itself with is in the [ADR](docs/adr/0001-scope.md).

| Who | What depends on them | Limits |
|---|---|---|
| Zcash testnet lightwalletd ([`TESTNET.zcash.lightwalletd`](crates/core/src/params.rs)) | Serving and `CONFIRMED` depend on one server's tip, blocks and transactions. A server that reports a payment that never happened can get it confirmed and served. | The watcher checks [block consistency](crates/zcash-watch/README.md#sync) and [payment details](spec/v1.md#1-rules-and-owners). It does not verify transaction proofs, signatures or inclusion in a block. See the [rule for a second source before payout](spec/v1.md#24-confirmations-payment-deadline-and-nonce-lifetime). |
| BSC testnet RPC chosen by the operator | The adapter reads `paymentOf(invoiceKey)` in the block that the node calls final. Repeated false matches can mean `SETTLED` without a payout, and the merchant unpaid. `facilitator serve` starts the payouts. | No second node checks the answer. The adapter compares it with the [hash of the payee and amount](spec/v1.md#22-nonce-and-invoice-key), which a lying node can compute too. The [connection checks](spec/v1.md#1-rules-and-owners) rely on the same node. |
| [Merchant API key](spec/v1.md#if-a-merchant-key-leaks) | A leaked key lets its holder issue invoices, use up the merchant's open and 24-hour invoice caps and, for a nonce they know, read the invoice or use its `serve` answer. | The holder cannot read another merchant's invoices or redirect payouts. |

## Layout

| Directory | What lives there |
|---|---|
| `spec/` | specification, the memo-binding rules it builds on, test vectors, contract ABI |
| `crates/` | Rust workspace ([list](crates/README.md)) |
| `contracts/` | settlement contract and mock token (Foundry) |
| `pay-page/` | the testnet checkout and a local demo (TypeScript) |
| `deploy/` | the pinned container image for the hosted testnet demo, which is not written yet |
| `evidence/` | the main claims with their proofs, and how the contract was funded |
| `docs/adr/` | decision records |
| `docs/spikes/`, `spikes/` | results of experiments, and their throwaway code |

## On BSC testnet

`Settlement`: `0x4E4fB71156Fbe863531fc77B44da4071dC87a283`, paying in
tUSDT (mock), `0xDD1e1664dC44E4B09F085fF0932fa17836b18cF5`.

| Address | Role |
|---|---|
| `0xAabbd0b3e1a37CBfcd9784658b287dBb63De2EfB` | deployer: no role after the deployment |
| `0xc8e39Fd3c72586463Ee5dC2e57373f62f0bb2248` | owner: merchants, daily cap, pause, ownership transfer |
| `0x2f97FA52C224F503AFE3870aD5B5Df59A6a1B925` | settler: the only role that can call `settle`; also holds gas |

The token has no value and these are throwaway testnet keys. The source of both contracts is
verified on BscScan testnet: [`Settlement`](https://testnet.bscscan.com/address/0x4E4fB71156Fbe863531fc77B44da4071dC87a283#code),
[tUSDT (mock)](https://testnet.bscscan.com/address/0xDD1e1664dC44E4B09F085fF0932fa17836b18cF5#code).

What each key can do: [`contracts/README.md`](contracts/README.md). How it was funded:
[`evidence/`](evidence/2026-12-22-bsc-testnet-funding.md). Every transaction and how to check it:
[`evidence/PROOF.md`](evidence/PROOF.md).

## Build and test

You need the Rust toolchain (rustup installs the version pinned in [`rust-toolchain.toml`](rust-toolchain.toml)) and
a C compiler. The contracts need Foundry, and the pay page needs Node 24 or newer.

```sh
cargo build --workspace --locked
cargo test --workspace --locked
```

To see the pay page demo: [`pay-page/README.md`](pay-page/README.md#run-locally).

## Checks

GitHub Actions runs these commands on pull requests (the pay page ones only when `pay-page/` or `spec/` changes).
Run the ones your change calls for before you open one:

```sh
.github/ci/check-repo.sh
.github/ci/test-check-repo.py
cargo build --workspace --locked
cargo test --workspace --locked
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo deny --all-features check -D advisory-not-detected
cargo audit
git submodule update --init && (cd contracts && forge fmt --check && forge test)
# needs the submodules, and anvil, forge and cast on the PATH
cargo test -p bsc-settle --test anvil --locked -- --ignored
(cd pay-page && npm ci && npm test && npm run check && npm run build && npm run test:qr)
```

The checks also need git, Python 3.11 or later, cargo-deny and cargo-audit. On Linux x86_64,
`.github/ci/install-cargo-tools.sh <directory>` installs the last two; put that
directory on your `PATH`.

A release is built with `cargo build --release -p facilitator --locked`. Tests do not build with `--release`: they
use an in-memory contract that a release must not contain.

A weekly workflow checks the dependencies for new advisories, and compares the versions of four Zcash crates and of the Rust toolchain with those
of [Zenvoy402](https://github.com/deegalabs/zenvoy402).

## Secrets

Every secret is a file with mode 0600, never an environment variable or an argument. The process refuses a
file that another user owns or that others can read.

To report a vulnerability: [`SECURITY.md`](SECURITY.md).

## Contributing

The commit rules, the pull request checklist and how AI use is disclosed: [`CONTRIBUTING.md`](CONTRIBUTING.md).

News: [@Zenvoy402 on X](https://x.com/Zenvoy402).

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option. `contracts/` is
[MIT](contracts/LICENSE) only, and the libraries in `contracts/lib/` keep their own licenses.
