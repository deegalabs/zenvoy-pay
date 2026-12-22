# Funding the settlement contract on BSC testnet

Date: 2026-12-22. Chain id 97. The steps below ran once, in this order. Contract addresses, gas used and the results of
`settle`: [spike note](../docs/spikes/2026-12-22-bsc-testnet-evm-target.md).

A deployment has no float until step 2 and the settler cannot pay until step 4. The token is tUSDT (mock) and has no
value; the deployer's tBNB came from the BNB Chain faucet before step 1.

| Step | Key | What | Amount | Transaction |
|---|---|---|---|---|
| 1 | deployer | gas to the owner, `0xc8e39Fd3c72586463Ee5dC2e57373f62f0bb2248` | 0.005 tBNB | `0x2482dd4d09d8e40cae27568ebc99f1aa54755df22cf5f109f6a0f5f6a43e38c8` |
| 2a | deployer | create the token, whole supply to the deployer | 1,000,000 tUSDT (mock) | `0xb930341bf245e6159905a2e5d46ad0cdf17657bec79566441c9111fe20fede04` |
| 2b | deployer | create `Settlement`, which sets the daily cap | 100 tUSDT (mock) per UTC day | `0x810d5ccd2e67c573c1520bb2a622ae09324086922dd1af62c3584cb28eb7fb61` |
| 2c | deployer | float to the contract | 1,000 tUSDT (mock) | `0x39e438aa5f6153b42212258294d9638445dc9ca230707bb2a3071b7e6f70ecfb` |
| 2d | deployer | the rest to the owner | 999,000 tUSDT (mock) | `0x99b3456abdf87f68fb4e5a594cd2b853c2925942e6d5492f8ea12c14325870a6` |
| 3 | owner | register the merchant `0x393Ee16ce488Cff430cde2817292E1438847dF4B` | | `0xfc6ee969281440e05045eb372c413e03687fc9623de5a39a7db4542611a198e3` |
| 4 | deployer | gas to the settler, `0x2f97FA52C224F503AFE3870aD5B5Df59A6a1B925` | 0.005 tBNB | `0x951096d7b99486685efe04d14780d1798d4a3c9b356aeb59a7dac8a8941e34c8` |

## Commands

Steps 1 and 4, with `TO` as the owner and then the settler:

```sh
cast send "$TO" --value 0.005ether --legacy --rpc-url "$RPC" \
    --keystore "$DEPLOYER_KEYSTORE" --password-file "$DEPLOYER_PASSWORD_FILE"
```

Steps 2 and 3 are the two scripts in [`contracts/README.md`](../contracts/README.md#deploy-and-register), with:

```sh
export SUPPLY=1000000000000000000000000 FLOAT=1000000000000000000000 DAILY_CAP=100000000000000000000
```

Check before the first payment, with the two contract addresses in `TOKEN` and `SETTLEMENT`, and the two accounts in
`MERCHANT` and `SETTLER`:

```sh
cast call "$TOKEN" "balanceOf(address)(uint256)" "$SETTLEMENT" --rpc-url "$RPC"        # the float: 1000e18
cast call "$SETTLEMENT" "dailyCap()(uint256)" --rpc-url "$RPC"                         # 100e18
cast call "$SETTLEMENT" "registered(address)(bool)" "$MERCHANT" --rpc-url "$RPC"       # true
cast balance --ether "$SETTLER" --rpc-url "$RPC"                                       # gas: 0.005
```

The values in the comments are those before any payment. After the recorded `settle` of 5 tUSDT (mock), the float reads
995e18 and the settler holds less than 0.005 tBNB.

At the 0.1 gwei used here, 0.005 tBNB pays for about 450 calls like the recorded `settle` (109,258 gas).
