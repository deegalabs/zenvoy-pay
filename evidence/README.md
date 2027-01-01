# evidence

What was recorded on the testnets. Pairs of a payment and its settlement come with the demo (M5); there is none yet.

[PROOF.md](PROOF.md) lists, by milestone, the main claims of the repository, the proof of each and how to check it.

- [2026-12-22-bsc-testnet-funding.md](2026-12-22-bsc-testnet-funding.md): float, daily cap and gas of the settlement
  contract on BSC testnet.

## verify-evidence

It checks that a payment on Zcash testnet and a payout on BSC testnet belong to the same invoice. No pair is published
yet, and no incoming viewing key.

```sh
cargo build --release --locked -p verify-evidence
target/release/verify-evidence --incoming-viewing-key-file <PATH> --shop <ZCASH_ADDRESS> --payee <BSC_ADDRESS> \
  --bsc-rpc <URL> <ZCASH_TXID> <BSC_TX_HASH>
target/release/verify-evidence --nonce <NONCE> --bsc-rpc <URL> <BSC_TX_HASH>
```

The first form checks a pair. The second checks the payout alone, for a payer: your wallet shows the Zcash payment you
made, and this shows the payout for the same nonce. It needs no key and says nothing about Zcash.

- Do not use `cargo run`: it can print all the arguments, also a key that was pasted by mistake.
- `<ZCASH_TXID>` is the id as explorers show it, without `0x`. `<BSC_TX_HASH>` begins with `0x`.
- Take `--payee` from the shop, or from a list that the shop confirms. An address copied from the payout proves nothing.
- `--bsc-rpc` is a node of BSC testnet. `--lightwalletd <URL>` asks another Zcash server than the one of the service.
- Other users of your machine can see the arguments, and your shell keeps them. The nonce is one of them. Use servers
  without a key in the URL.

A good pair ends with exit code 0 and these lines:

```
zcash: block <HEIGHT>, <DEPTH> deep; <VALUE> zat to <ZCASH_ADDRESS>; nonce <NONCE>
bsc: chain 97, contract <CONTRACT>, block <HEIGHT>: <AMOUNT> units to <BSC_ADDRESS>
MATCH
```

With `--nonce` the first line is `zcash: not checked`, and on success the last one is `MATCH payout-only`. Its exit code is
0 too, for the payout alone. **A script compares the whole last line**, not the exit code alone and not a word in the
output: a payer chooses the nonce, and can write any word there.

Every failure has another exit code. Its last line is on standard error and has one of these forms:

| Last line | Meaning |
|---|---|
| `MISMATCH no-payment-to-the-shop` | the key opens no output with a value to this address, in the pool that payments are made in |
| `MISMATCH no-invoice-in-the-memo` | it opens one, and no memo there names a nonce |
| `MISMATCH bsc-transaction-reverted` | the BSC transaction was undone, so it paid nobody |
| `MISMATCH no-payout-of-the-contract` | the published contract made no payout in it |
| `MISMATCH other-invoice` | it did, for another nonce |
| `MISMATCH other-payee` | it paid another address than `--payee` |
| `MISMATCH contract-record-differs` | the contract does not hold this payee and amount for the invoice |
| `NOT CHECKED zcash-transaction-not-found` | the server does not have it. The test network is reset now and then |
| `NOT CHECKED zcash-transaction-unreadable` | what the server sent is not the transaction with this id, or its values add up to more than fits |
| `NOT CHECKED zcash-transaction-not-confirmed` | it is in no block, or not as deep as the service waits for |
| `NOT CHECKED zcash-server` | no answer, or one that this program can see is wrong |
| `NOT CHECKED bsc-transaction-not-found` | the node has no receipt of it |
| `NOT CHECKED bsc-transaction-not-final` | its block is newer than the one the node calls final. Try again later |
| `NOT CHECKED other-chain` | the node is not on BSC testnet |
| `NOT CHECKED bsc-node` | no answer, or one that is too large or that this program can see is wrong |
| `NOT CHECKED arguments` | an argument is missing or wrong, or the address is not one of this key |
| `NOT CHECKED program` | the program could not do its work |

`MISMATCH` speaks against the evidence, as far as the servers tell the truth. `NOT CHECKED` does not. It stops at the first
reason, and lines before the last one show what was found until then.

### What a match shows

MATCH means the two records agree. It does not show that the Zcash payment was the first with that memo.

The program computes the Zcash id from the bytes, opens the outputs itself, and takes the value, the address and the nonce
from there. It computes the invoice key from the nonce, and compares the payout with the record of the contract. The two
amounts are printed and not compared: the payout is a mock token at a fixed rate.

What it does not show:

- That the servers tell the truth. The block and the depth of the payment are the word of the Zcash server, and the proofs
  and signatures of the transaction are not checked. Everything about the payout is the word of one BSC node: the block,
  that it is final, the event and the record of the contract. A server can show a payment or a payout that never
  happened. Use servers that you trust, and ask others too.
- That the payment caused the payout. The payout can be older, and whoever knows a nonce can pay with that memo.
- That the shop address and `--payee` belong to the same shop. You type them in.
- Whether the value is enough for the invoice, who paid, whether the payment was in time, and whether the shop served
  anything.
- Anything about a payout of an earlier contract. The program knows the one it was built with, which the line `bsc:` names.

The Zcash server learns your IP address and which transaction you ask for. The BSC node learns your IP address, the
transaction and the invoice key, as an explorer does. The incoming viewing key and the nonce are sent to nobody.

### Without this program

The payout can be checked by hand on an explorer of BSC testnet. The transaction has to have succeeded, in a block that is
finalized, and it has an event `Settled`. Compare the address that emitted it with `Settlement` in
[PROOF.md](PROOF.md#m2-contract-and-payout) first: anybody can deploy a copy of the contract and pay there. The merchant in
the event has to be the address that the shop gave you.

The first topic after the name of the event is the invoice key: `keccak256(abi.encode(keccak256(nonce), 97))`. With `cast`
of Foundry:

```sh
NONCE_HASH=$(cast keccak "$(cast from-utf8 -- '<NONCE>')")
cast keccak "$(cast abi-encode 'f(bytes32,uint256)' "$NONCE_HASH" 97)"
```

The event alone is not the record. Read `paymentOf` of the same contract with that key too, at a finalized block that is not
below the one of the transaction: it has to be `keccak256(abi.encode(merchant, amount))`, with the merchant and the amount
of the event.

The payment cannot be read on an explorer, because it is shielded. The trial program `uivk-decrypt` in
[`spikes/viewonly`](../spikes/viewonly/README.md) opens it with an incoming viewing key too, and is not kept up to date. We
know of no tool of others that does, and have not looked for all of them.
