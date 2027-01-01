# Proof index

For each milestone, the main claims of this repository and what proves them. Every transaction is on BSC testnet (chain id 97) or
Zcash testnet. The tokens have no value.

- "Checked on" is the last day someone ran the command of the row and got the result in the claim. **UNVERIFIED** means
  that the proof was recorded once and not checked again; the row says why.
- "Re-check" names a command from [Commands](#commands), or says what a new check needs.
- `.github/ci/check-proof.py` fails when a row holds a hash or an address that no file linked in that row holds. It does
  not ask any network.

**Not shown yet:** a Zcash payment that led to a settlement on BSC. The transactions below were sent by hand, and the
service that links the two chains is not written.

## M0: rules, pins and checks

Nothing on chain.

| Claim | Proof | Re-check | Checked on |
|---|---|---|---|
| The four Zcash crate pins are exact, workflow actions are pinned by commit, and the vendored x402 vectors are the listed files | [`check-repo.sh`](../.github/ci/check-repo.sh) | `repo` | 2026-12-22 |

## M1: spikes

| Claim | Proof | Re-check | Checked on |
|---|---|---|---|
| Two Zcash testnet transactions that the view-only spike reads are mined, at heights 4771659 and 4771664 | `a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c`, `ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc` ([note](../docs/spikes/2026-12-22-testnet-lightwalletd-servers.md)) | `zcash` | 2026-12-22 |
| Two view-only accounts each detect one of those payments and read its memo, and each UIVK alone opens its own payment and not the other | output recorded in the [note](../docs/spikes/2026-12-22-view-only-accounts-and-uivk.md) | with new keys and payments: [`spikes/viewonly`](../spikes/viewonly/README.md) | **UNVERIFIED**: the keys are not published |
| Two public testnet lightwalletd servers serve compact blocks and `GetTransaction` | [`lightwalletd.txt`](../spikes/network/output/lightwalletd.txt) ([note](../docs/spikes/2026-12-22-testnet-lightwalletd-servers.md)) | `network` | 2026-12-22 |
| Of the public BSC testnet RPC endpoints tried, only `bsc-testnet-rpc.publicnode.com` both works and selects X25519MLKEM768; those under `bnbchain.org` answer with TLS 1.2 | [`tls-openssl.txt`](../spikes/network/output/tls-openssl.txt), [`tls-rustls.txt`](../spikes/network/output/tls-rustls.txt), [`bsc-chain-id.txt`](../spikes/network/output/bsc-chain-id.txt) ([note](../docs/spikes/2026-12-22-bsc-rpc-tls-groups.md)) | `network` | 2026-12-22 |
| In a local container, the pinned Caddy selects X25519MLKEM768 by default when the client offers it | [`caddy.txt`](../spikes/network/output/caddy.txt) ([note](../docs/spikes/2026-12-22-caddy-tls-groups.md)) | `network` | 2026-12-22 |
| `alloy` 2.9.0 uses the installed TLS provider, but by default trusts the roots of the operating system | [`tls.txt`](../spikes/alloy-fallback/output/tls.txt) ([note](../docs/spikes/2026-12-22-alloy-tls-provider-and-roots.md)) | `alloy-tls` | 2026-12-22 |
| RUSTSEC-2026-0387 applies to the `alloy` signer. In the x86_64 release builds tested (`rustc` 1.99.1), no branch inside the listed subtraction depended on a secret; the note records a branch next to it that does, and a decision that is still open | [`ct.txt`](../spikes/alloy-fallback/output/ct.txt), [`neg-disassembly.txt`](../spikes/alloy-fallback/output/neg-disassembly.txt) ([note](../docs/spikes/2026-12-22-alloy-signer-timing-advisory.md)) | `alloy-ct` | 2026-12-22 |
| BSC testnet mines legacy (type 0) transactions | the nine transactions of M2 ([note](../docs/spikes/2026-12-22-bsc-testnet-legacy-transactions.md)) | `receipt` | 2026-12-22 |
| BSC testnet runs `PUSH0` and the `cancun` opcodes `MCOPY`, `TSTORE` and `TLOAD`, and refuses an undefined opcode | simulated calls, nothing sent ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | `opcodes` | 2026-12-22 |
| Not shown yet: a person pays from NoirWallet or from a ZIP-321 QR code, with the memo | no proof yet | a Zcash testnet payment made that way, and its note | |

## M2: contract and payout

| Contract | Address | Re-check | Checked on |
|---|---|---|---|
| `Settlement` | `0x4E4fB71156Fbe863531fc77B44da4071dC87a283` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | `code` | 2026-12-22 |
| tUSDT (mock) | `0xDD1e1664dC44E4B09F085fF0932fa17836b18cF5` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | `code` | 2026-12-22 |

Transactions, in the order they were mined. Status and block were read from two public endpoints.

| Claim | Transaction | Block | Status | Re-check | Checked on |
|---|---|---|---|---|---|
| The deployer sent 0.005 tBNB to the owner for gas | `0x2482dd4d09d8e40cae27568ebc99f1aa54755df22cf5f109f6a0f5f6a43e38c8` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905251 | success | `receipt` | 2026-12-22 |
| tUSDT (mock) was created | `0xb930341bf245e6159905a2e5d46ad0cdf17657bec79566441c9111fe20fede04` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905269 | success | `receipt` | 2026-12-22 |
| `Settlement` was created | `0x810d5ccd2e67c573c1520bb2a622ae09324086922dd1af62c3584cb28eb7fb61` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905276 | success | `receipt` | 2026-12-22 |
| 1,000 tUSDT (mock) of float went to `Settlement` | `0x39e438aa5f6153b42212258294d9638445dc9ca230707bb2a3071b7e6f70ecfb` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905284 | success | `receipt` | 2026-12-22 |
| The other 999,000 tUSDT (mock) went to the owner | `0x99b3456abdf87f68fb4e5a594cd2b853c2925942e6d5492f8ea12c14325870a6` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905291 | success | `receipt` | 2026-12-22 |
| The owner registered the merchant `0x393Ee16ce488Cff430cde2817292E1438847dF4B` | `0xfc6ee969281440e05045eb372c413e03687fc9623de5a39a7db4542611a198e3` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905304 | success | `receipt` | 2026-12-22 |
| The deployer sent 0.005 tBNB to the settler for gas | `0x951096d7b99486685efe04d14780d1798d4a3c9b356aeb59a7dac8a8941e34c8` ([record](2026-12-22-bsc-testnet-funding.md)) | 149905361 | success | `receipt` | 2026-12-22 |
| The settler paid the merchant 5 tUSDT (mock) with `settle` | `0x62c548cbf0b34af30b0d6db35e7080ea991031d946a557798316f5930b0f75f6` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | 149905378 | success | `receipt` | 2026-12-22 |
| A second `settle` of the same invoice was refused | `0xebe9f3c90f7b4992f060c8b24b18199cd840c44f3658856435e9dca6d7f61225` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | 149905407 | reverted | `receipt`, `refused` | 2026-12-22 |

| Claim | Proof | Re-check | Checked on |
|---|---|---|---|
| The creation code sent in both deployments is the build of `contracts/` | hashes in [`bytecode.sha256`](../contracts/script/bytecode.sha256) | `build`, then `creation` | 2026-12-22 |
| The source of both contracts is verified on BscScan testnet | BscScan accepted the source of `contracts/` for both addresses, compiler 0.8.39 | `source` | 2026-12-25 |
| The contract records, under the invoice key, that 5 tUSDT (mock) was paid to that merchant | `0x45258947a795aff4c2ad868ad67904710b47f120bb3925f9e180a3e24dd02d77` ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | `payment` | 2026-12-22 |
| The owner of `Settlement` is `0xc8e39Fd3c72586463Ee5dC2e57373f62f0bb2248` and its settler is `0x2f97FA52C224F503AFE3870aD5B5Df59A6a1B925` | [note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md) | `roles` | 2026-12-22 |
| After the two `settle` calls, the daily cap is 100, the float 995 and the merchant's balance 5 tUSDT (mock) | [record](2026-12-22-bsc-testnet-funding.md), [note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md) | `balances` | 2026-12-22 |
| The settler key cannot register a merchant | simulated call, nothing sent ([note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md)) | `not-owner` | 2026-12-22 |
| The Rust adapter `bsc-settle` pays an invoice once on a local `anvil` | [`anvil.rs`](../crates/bsc-settle/tests/anvil.rs); no transaction of this adapter on BSC testnet yet | `adapter` | 2026-12-22 |

## M3 to M6

| Milestone | Proof | What will produce it |
|---|---|---|
| M3: invoices | no proof yet | the tests marked "planned (M3)" in [`spec/v1.md`](../spec/v1.md) |
| M4: merchant and payer | no proof yet | the tests marked "planned (M4)" in [`spec/v1.md`](../spec/v1.md), and a payment on Zcash testnet followed by its settlement on BSC testnet |
| M5: evidence and demo | no proof yet | recorded payment and settlement pairs, checked with [`verify-evidence`](README.md#verify-evidence), and the hosted testnet demo, with the key exchange of its endpoints read from outside |
| M6: freeze and submission | no proof yet | the same checks, run again on the submitted commit |

## Commands

From the root of the repository. `cast`, `forge` and `anvil` are the pinned Foundry: run
[`.github/ci/install-foundry.sh`](../.github/ci/install-foundry.sh) with a directory, and add that directory to the PATH.
`build` and `adapter` also need `git submodule update --init`, and `build` needs `jq`. `HASH` is the transaction of the row.

```sh
RPC=https://bsc-testnet-rpc.publicnode.com   # or https://data-seed-prebsc-1-s1.bnbchain.org:8545
SETTLEMENT=0x4E4fB71156Fbe863531fc77B44da4071dC87a283
TOKEN=0xDD1e1664dC44E4B09F085fF0932fa17836b18cF5
MERCHANT=0x393Ee16ce488Cff430cde2817292E1438847dF4B
KEY=0x45258947a795aff4c2ad868ad67904710b47f120bb3925f9e180a3e24dd02d77
```

| Name | Command | Expected |
|---|---|---|
| `repo` | `.github/ci/check-repo.sh` | exit 0 |
| `zcash` | `python3 -I spikes/network/lightwalletd.py testnet.zec.rocks:443 testnet.lwd.zfnd.org:443` | each `GetTransaction` line has the height of the row and ends in `True` |
| `network` | `spikes/network/run.sh`, then `git diff spikes/network/output` | dates, chain heights, node names, error ids and the order of some lines differ |
| `alloy-tls` | `spikes/alloy-fallback/run-tls.sh`, then `git diff spikes/alloy-fallback/output` | only the date differs |
| `alloy-ct` | `spikes/alloy-fallback/run-ct.sh`, then `git diff spikes/alloy-fallback/output` | only the date differs, with the same toolchain |
| `receipt` | `cast receipt "$HASH" --rpc-url "$RPC"` | block and status of the row, `type` 0 |
| `code` | `cast code "$ADDRESS" --rpc-url "$RPC"`, with the address of the row | not `0x` |
| `build` | `contracts/script/check-build.sh` | exit 0 |
| `creation` | `cast tx "$HASH" input --rpc-url "$RPC" \| cut -c1-$((2 + 2 * SIZE)) \| tr -d '\n' \| sha256sum`, with `SIZE` 3696 for `Settlement` and 2695 for tUSDT (mock) | the `bytecode` hash of that contract |
| `source` | `curl "https://api.etherscan.io/v2/api?chainid=97&module=contract&action=getsourcecode&address=$ADDRESS&apikey=$ETHERSCAN_API_KEY"`, with the address of each contract | `ContractName` is `Settlement` or `MockStablecoin`, and `SourceCode` is not empty |
| `payment` | `cast call "$SETTLEMENT" "paymentOf(bytes32)(bytes32)" "$KEY" --rpc-url "$RPC"` | what `cast keccak "$(cast abi-encode 'f(address,uint256)' "$MERCHANT" "$(cast to-wei 5)")"` prints |
| `refused` | `cast call "$SETTLEMENT" --data "$(cast tx "$HASH" input --rpc-url "$RPC")" --from "$(cast tx "$HASH" from --rpc-url "$RPC")" --rpc-url "$RPC"` | `AlreadySettled` |
| `opcodes` | `cast rpc eth_call '{"data":"CODE"}' latest --rpc-url "$RPC"`, with `CODE` `0x5f5ff3`, `0x5f5f5f5e00`, `0x5f5f5d5f5c00`, then `0x0c` | `0x` for the first three, an error about the opcode for `0x0c` |
| `roles` | `cast call "$SETTLEMENT" "owner()(address)" --rpc-url "$RPC"`, then the same with `settler()(address)` | the two addresses of the row |
| `balances` | `cast call "$SETTLEMENT" "dailyCap()(uint256)" --rpc-url "$RPC"`, then `cast call "$TOKEN" "balanceOf(address)(uint256)" "$ADDRESS" --rpc-url "$RPC"`, with `ADDRESS` `$SETTLEMENT` and `$MERCHANT` | 100e18, 995e18 and 5e18, until another payment |
| `not-owner` | `cast call "$SETTLEMENT" "registerMerchant(address)" "$MERCHANT" --from "$(cast call "$SETTLEMENT" "settler()(address)" --rpc-url "$RPC")" --rpc-url "$RPC"` | `OwnableUnauthorizedAccount` |
| `adapter` | `cargo test -p bsc-settle --test anvil --locked -- --ignored` | 1 passed |
