# zenvoy-pay

An x402 facilitator: a merchant on BNB Chain takes a shielded ZEC payment and is paid in a mock token.
Zcash testnet and BSC testnet only.

**Status: foundations, testnet only. Nothing here is audited.** The rules, the pins and the checks are here. The service, the contract and the
pay page are not written yet.

- [`spec/v1.md`](spec/v1.md): the rules, who enforces each one, and the parameters.
- [`docs/adr/0001-scope.md`](docs/adr/0001-scope.md): scope, rejected options and trade-offs (Proposed).

## Layout

| Directory | What lives there |
|---|---|
| `spec/` | specification, test vectors, contract ABI |
| `crates/` | Rust workspace ([list](crates/README.md)) |
| `contracts/` | settlement contract and mock token (Foundry) |
| `pay-page/` | the page a person pays on (one npm package, on its way) |
| `deploy/` | the hosted testnet demo |
| `evidence/` | recorded payments and settlements |
| `docs/adr/` | decision records |

## Checks

CI runs the same commands on every pull request:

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
```

A weekly job compares the Zcash pins and the Rust toolchain with Zenvoy402's and checks the dependencies
for new advisories.

## Secrets

Every secret is a file with mode 0600, never an environment variable or an argument. The process refuses a
file that another user owns or that others can read.
