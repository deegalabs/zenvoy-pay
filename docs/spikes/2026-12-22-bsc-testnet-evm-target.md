# Spike: which EVM target runs on BSC testnet

Question: do the pinned solc (0.8.39) and `evm_version` deploy and run on BSC testnet (chain id 97)?

Status: **answered, yes**. Both contracts are deployed on chain 97, compiled for `cancun`, and a settlement is mined.

## Measured on 2026-12-22

Opcode probes by `eth_call` with raw init code, on two public endpoints that run different clients
(`data-seed-prebsc-1-s1.bnbchain.org`, Geth v1.8.3; `bsc-testnet-rpc.publicnode.com`, reth-bsc v1.0.1), same result:

| Opcode | First target that has it | Result |
|---|---|---|
| `PUSH0` | shanghai | runs |
| `MCOPY`, `TSTORE`/`TLOAD` | cancun | runs |
| `CLZ` | osaka | runs |
| `0x0c` (undefined, control) | none | refused as an invalid opcode |

`Settlement` compiled for cancun, prague and osaka has the same size (3,696 bytes of creation code) and the same bytes
up to the metadata trailer, which holds a hash that depends on the target. The choice changes no instruction in this contract.
The mock token (2,695 bytes of creation code) is the same case.
`eth_estimateGas` for the creation of `Settlement` succeeds on chain 97: 791,459 gas for each target.

`forge script script/Deploy.s.sol` against chain 97, without `--broadcast`, simulates to the end. Forge estimates about
1.87 million gas for the four transactions, its safety margin included: 0.00019 tBNB at the 0.1 gwei the endpoint
reports.

On a local `anvil` with chain id 97, the whole path runs with legacy (type 0) transactions: deploy, register with the
owner key, settle, and a second settle refused.

## Deployed on BSC testnet, 2026-12-22

Built from `contracts/` at commit `7aa810d`; the creation code in both deployment transactions equals that build. Every
transaction below is legacy (type 0) and was mined, so chain 97 accepts that type.

| Contract | Address |
|---|---|
| tUSDT (mock) | `0xDD1e1664dC44E4B09F085fF0932fa17836b18cF5` |
| Settlement | `0x4E4fB71156Fbe863531fc77B44da4071dC87a283` |

| Input | Value |
|---|---|
| Deployer (holds no role) | `0xAabbd0b3e1a37CBfcd9784658b287dBb63De2EfB` |
| Owner | `0xc8e39Fd3c72586463Ee5dC2e57373f62f0bb2248` |
| Settler | `0x2f97FA52C224F503AFE3870aD5B5Df59A6a1B925` |
| Merchant | `0x393Ee16ce488Cff430cde2817292E1438847dF4B` |
| Supply, float, daily cap | 1,000,000, 1,000 and 100 tUSDT (mock) |
| Invoice key | `0x45258947a795aff4c2ad868ad67904710b47f120bb3925f9e180a3e24dd02d77` |

| Step | Transaction | Gas used | Result |
|---|---|---|---|
| Create tUSDT (mock) | `0xb930341bf245e6159905a2e5d46ad0cdf17657bec79566441c9111fe20fede04` | 540,970 | success |
| Create Settlement | `0x810d5ccd2e67c573c1520bb2a622ae09324086922dd1af62c3584cb28eb7fb61` | 784,141 | success |
| Fund the float | `0x39e438aa5f6153b42212258294d9638445dc9ca230707bb2a3071b7e6f70ecfb` | 51,625 | success |
| Send the rest to the owner | `0x99b3456abdf87f68fb4e5a594cd2b853c2925942e6d5492f8ea12c14325870a6` | 46,837 | success |
| Register a merchant, owner key | `0xfc6ee969281440e05045eb372c413e03687fc9623de5a39a7db4542611a198e3` | 47,484 | success |
| Settle 5 tUSDT (mock) | `0x62c548cbf0b34af30b0d6db35e7080ea991031d946a557798316f5930b0f75f6` | 109,258 | success |
| Settle the same invoice again | `0xebe9f3c90f7b4992f060c8b24b18199cd840c44f3658856435e9dca6d7f61225` | 27,383 | reverted |

- After both settle calls the merchant holds 5 tUSDT (mock), paid once. `paymentOf` holds the hash
  of that merchant and amount.
- `eth_estimateGas` for the repeated settle returns `AlreadySettled`. It was then sent with a fixed gas limit, to have
  the refusal mined.
- Registering a merchant with the settler key fails in simulation with `OwnableUnauthorizedAccount`; nothing was sent.
- All keys are throwaway testnet keys. The source was not verified on BscScan then (verified on 2026-12-25, see `evidence/PROOF.md`).

## Decision

Keep `evm_version = "cancun"`: BSC testnet runs it, and a newer target gains nothing here. The prague and osaka builds
were not deployed: outside the metadata trailer, they are byte for byte the cancun build.

Proofs by milestone: [`evidence/PROOF.md`](../../evidence/PROOF.md).
