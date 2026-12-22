# Spike: which EVM target runs on BSC testnet

Question: do the pinned solc (0.8.39) and `evm_version` deploy and run on BSC testnet (chain id 97)?

Status: **open**. Everything that needs no funds passes. The deployment itself waits for testnet coins.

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
`eth_estimateGas` for its creation succeeds on chain 97: 791,459 gas for each target.

`forge script script/Deploy.s.sol` against chain 97, without `--broadcast`, simulates to the end. Forge estimates about
1.87 million gas for the four transactions, its safety margin included: 0.00019 tBNB at the 0.1 gwei the endpoint
reports.

On a local `anvil` with chain id 97, the whole path runs with legacy (type 0) transactions: deploy, register with the
owner key, settle, and a second settle refused.

## Decision

Keep `evm_version = "cancun"`: BSC testnet runs it, and a newer target gains nothing here.

## Not yet shown

- A mined deployment and one mined call on chain 97.
- That chain 97 mines a legacy transaction.
