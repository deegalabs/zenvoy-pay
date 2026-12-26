# Zenvoy Pay

An x402 facilitator: a merchant on BNB Chain takes a shielded ZEC payment and is paid in a mock token.
Zcash testnet and BSC testnet only.

**Status: foundations, testnet only. Not audited by a third party.** The rules, the pins, the checks and the settlement
contract are here. The service that takes payments does not run yet: its server and its watcher are libraries that no
command starts. `facilitator` has only the command `check` and the command `restored`, which is run after a restore of
the database ([state of each crate](crates/README.md)). The [pay page](pay-page/README.md) reads invoices from a registered shop
on testnet only. No shop is registered yet. No one has tested a payment through the page with a real wallet.

- [`spec/v1.md`](spec/v1.md): the rules, who enforces each one, and the parameters.
- [`docs/adr/0001-scope.md`](docs/adr/0001-scope.md): scope, rejected options and trade-offs (Proposed).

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

GitHub Actions is set up to run these commands on pull requests (the pay page ones only when `pay-page/` or `spec/`
changes), but it is not starting jobs on this repository at the moment. Until it does, a maintainer runs the ones a
change calls for before the merge, and the pull request should say which ones ran:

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

A release is built with `cargo build --release -p facilitator --locked`. Tests do not build with `--release`: they
use an in-memory contract that a release must not contain.

A weekly workflow is written but does not work yet: GitHub Actions is not starting jobs here, and the token it
needs to read Zenvoy402, which is not public yet, is not set. It checks the dependencies for new advisories, and
compares the Zcash pins and the Rust toolchain with those of Zenvoy402.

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
