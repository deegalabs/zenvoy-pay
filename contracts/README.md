# contracts

`Settlement.sol` holds a float of a test token and pays each invoice to a registered merchant at most once. BSC
testnet only (chain id 97). Not audited by a third party.

## Rules the contract enforces

- `settle` reverts for an invoice key already paid, whatever the merchant or amount. The key is
  `keccak256(abi.encode(keccak256(bytes(nonce)), chainId))`; the nonce never goes on chain.
- `settle` reverts for any caller but the settler, any chain id but the chain's own, an unregistered merchant, a zero
  amount, an amount over what is left of the daily cap, and while paused.
- Only the owner registers and removes merchants, sets the cap and pauses. The owner and the settler can never be the
  same address, and the settler can never be registered as a merchant.
- `settle` is the only function that moves the float. There is no withdrawal and no upgrade.

| Key | Signs | Kept | Bounded by |
|---|---|---|---|
| settler | `settle` | facilitator host | the tokens that leave: only to registered merchants, within the daily cap and the float, until paused |
| owner | merchants, cap, pause, ownership transfer | off the facilitator host | nothing on chain |
| deployer | the deployment | anywhere | after a complete run, no role and no tokens, if it is neither of the other two addresses |

Limits to know:

- The cap counts per UTC day, so up to twice the cap can leave within minutes around 00:00 UTC.
- The settler is fixed at deployment. If its key leaks: pause, then deploy again. The old float stays in the old
  contract, which is acceptable only because the token has no value.
- `settled` says an invoice key was used, not who was paid. Before closing an invoice, compare `paymentOf` with
  `paymentHash(merchant, amount)` for that invoice.
- A nonce must never be used for two invoices, not even after a database restore: the second could not be paid.
- The key includes the chain id. If a chain changed its id, the contract would treat old invoices as unpaid.
- Each deployment has its own record of paid invoices. An invoice must store the contract address it is settled on.

## Pins

| Tool | Version | Why |
|---|---|---|
| Foundry | v1.11.0 | one binary, tests in Solidity |
| forge-std | v1.18.0 (`429be6e`) | |
| OpenZeppelin Contracts | v5.6.1 (`5fd1781`) | v5.7.0 changes `SafeERC20`, and its repository has no audit report for that version (read 2026-12-22) |
| solc | 0.8.39 | 2 entries in Solidity's known-bugs list, against 12 for 0.8.31; OpenZeppelin's `^0.8.20` excludes 0.9.0 |
| `evm_version` | cancun | see [the spike note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md) |

## Build and test

```sh
git submodule update --init contracts/lib/forge-std contracts/lib/openzeppelin-contracts   # not --recursive
cd contracts
forge fmt --check && forge test
./script/check-build.sh    # two clean builds, identical bytecode
```

## Deploy and register

Keys stay in encrypted keystores outside the repository; never pass a private key on the command line. Amounts have 18
decimals. Without `--broadcast` both commands only simulate.

```sh
export OWNER=0x... SETTLER=0x... DAILY_CAP=... FLOAT=... SUPPLY=...
forge script script/Deploy.s.sol --rpc-url "$RPC" --legacy --slow \
    --sender "$DEPLOYER" --keystore "$DEPLOYER_KEYSTORE" --password-file "$DEPLOYER_PASSWORD_FILE" --broadcast

# With the owner key, not on the facilitator host:
export SETTLEMENT=0x... MERCHANT=0x...
forge script script/RegisterMerchant.s.sol --rpc-url "$RPC" --legacy --slow \
    --sender "$OWNER" --keystore "$OWNER_KEYSTORE" --password-file "$OWNER_PASSWORD_FILE" --broadcast
```

Take the payout address from the merchant directly, over a channel that does not pass through the facilitator host, and
compare it with the address the host has before signing the registration.

Both scripts refuse any chain but BSC testnet and a local one (31337). The deployment is refused, before anything is
sent, when `SETTLER` equals `OWNER`. What is not sent to the contract as float goes to the owner.
