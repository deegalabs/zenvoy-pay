# Spike: does BSC testnet accept legacy (type 0) EIP-155 transactions?

Date: 2026-12-22. Issue #48. Chain id 97, sent through a public RPC endpoint of BNB Chain.

**Yes.** Nine legacy transactions from three keys were mined: transfers of tBNB, contract creations and contract calls.
Read back from the chain, each has type `0x0` and a signature `v` of 229 or 230, which is `97 * 2 + 35` or `+ 36`: the
EIP-155 form for chain id 97. The gas price was 0.1 gwei.

| Example | Transaction | `v` | Block |
|---|---|---|---|
| tBNB transfer | `0x2482dd4d09d8e40cae27568ebc99f1aa54755df22cf5f109f6a0f5f6a43e38c8` | 229 | 149905251 |
| `settle` call | `0x62c548cbf0b34af30b0d6db35e7080ea991031d946a557798316f5930b0f75f6` | 229 | 149905378 |
| owner's call | `0xfc6ee969281440e05045eb372c413e03687fc9623de5a39a7db4542611a198e3` | 230 | 149905304 |

The other six are in the [deployment note](2026-12-22-bsc-testnet-evm-target.md) and in
[`evidence/`](../../evidence/2026-12-22-bsc-testnet-funding.md).

## Decision

The narrow client can sign legacy EIP-155 transactions; it needs no other type for BSC testnet. This does not show that
the network will always accept them, or that every endpoint does.
