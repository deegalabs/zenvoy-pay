# evidence

What was recorded on the testnets. Pairs of a payment and its settlement come with the demo (M5); there is none yet.

[PROOF.md](PROOF.md) lists, by milestone, the main claims of the repository, the proof of each and how to check it.

- [2026-12-22-bsc-testnet-funding.md](2026-12-22-bsc-testnet-funding.md): float, daily cap and gas of the settlement
  contract on BSC testnet.

## verify-evidence

It opens what a transaction pays to a shop, with the incoming viewing key of the shop's account. **The payout on BSC
testnet is not checked yet**, so no result here says that a payment and a payout belong together.

```sh
cargo build --release --locked -p verify-evidence
target/release/verify-evidence --incoming-viewing-key-file <PATH> --shop <ZCASH_ADDRESS> <ZCASH_TXID>
```

Do not use `cargo run`: it can print all the arguments, also a key that was pasted by mistake.

`<ZCASH_TXID>` is the id as explorers show it, without `0x`. `--lightwalletd <URL>` asks another server than the one of
the service. No incoming viewing key is published yet.

When it finds a payment, it prints one line for each nonce that the transaction pays for at this address, and then ends
with an error code all the same, because half of the check is missing:

```
zcash: block <HEIGHT>, <DEPTH> deep; <VALUE> zat to <ZCASH_ADDRESS>; nonce <NONCE>
NOT CHECKED bsc-side
```

The last line of every failure is on standard error and has one of these forms:

| Last line | Meaning |
|---|---|
| `MISMATCH no-payment-to-the-shop` | the key opens no output with a value to this address, in the pool that payments are made in |
| `MISMATCH no-invoice-in-the-memo` | it opens one, and no memo there names a nonce |
| `NOT CHECKED zcash-transaction-not-found` | the server does not have it. The test network is reset now and then |
| `NOT CHECKED zcash-transaction-unreadable` | what the server sent is not the transaction with this id, or its values add up to more than fits |
| `NOT CHECKED zcash-transaction-not-confirmed` | it is in no block, or not as deep as the service waits for |
| `NOT CHECKED zcash-server` | no answer, or one that this program can see is wrong |
| `NOT CHECKED arguments` | an argument is missing or wrong, or the address is not one of this key |
| `NOT CHECKED program` | the program could not do its work |
| `NOT CHECKED bsc-side` | a payment was found, and the payout was not looked at |

`MISMATCH` speaks against the evidence. `NOT CHECKED` does not. A script reads the exit code or the whole last line, not
a word in the output: a payer chooses the nonce, and can write any word there.

What the line `zcash:` shows: a transaction with this id has outputs to this address, with this value and with a memo
that names this nonce. The program computes the id from the bytes and opens the outputs itself.

What it does not show:

- That the transaction is in that block of the test network, and how deep. That is the word of the server, and the
  proofs and signatures of the transaction are not checked. So a server can show a transaction that was never mined, with any
  value. Use one that you trust, and ask a second one with `--lightwalletd`.
- Whether an invoice with this nonce was issued, and whether the value is enough for it.
- Who paid, whether the payment was in time, and whether the shop served anything.
- That the address is that of a shop you know. You type it in.

The server learns your IP address and which transaction you ask for. The key is sent to nobody.
