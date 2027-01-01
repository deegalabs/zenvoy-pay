# ADR-0001: scope, settlement adapters and contract tooling

- Status: **Proposed**
- Date: 2026-12-22
- Proposed by: the maintainers. Accepted by: nobody yet; a maintainer accepts it and adds role and date.

## Context

An x402 client such as Zenvoy402 can pay in shielded ZEC. A merchant on BNB Chain wants to be paid
there. This repository connects the two: it takes the shielded payment and pays the merchant in a mock
token on BSC testnet. It was started for the BNB Privacy Hackathon, so the scope must stay small.

## Decision

### Scope

- Testnets only: Zcash testnet and BSC testnet (chain id 97). No flag selects another network. A main
  network needs a new record. The adapter can also sign for chain id 31337, a development node on the
  same machine; only tests ask for it.
- A repository of its own. Zenvoy402, the buyer's side, is not changed by this work.
- DeegaLabs runs the facilitator, for merchants on testnet. A merchant that runs its own is not built.
- The payout is a mock token, named as a mock wherever it is shown, at a fixed rate labelled as fixed.
- Who enforces each protocol rule is written in [`spec/v1.md`](../../spec/v1.md), before the code.

### The payout chain is an adapter

- One chain-neutral trait, `Settlement` in `crates/core` (package `pay-core`), with three calls to the
  chain: `settle`, `is_settled` and `receipt`. The payee and the amount are types of the adapter, which the
  rest of the workspace stores and shows as text.
- `crates/bsc-settle` is its first adapter and holds all EVM code. No chain type appears outside an
  adapter crate, and `crates/core/tests/evm_boundary.rs` fails when a chain crate does.
- An EVM test network can reuse `bsc-settle`, with its own deployment of the contract, its own parameters and the code
  changes listed in `crates/README.md`. Any other chain is another adapter crate behind the same trait. Either is added only when there is a reason to.
- One adapter value serves one deployed contract. An invoice stores the adapter's name for its chain and
  contract, because another contract knows nothing of earlier payouts. The adapter refuses a payout that
  names another one.
- The adapter hashes the nonce and derives the contract's invoice key, so no hash function of one chain
  appears outside it. Other crates ask the trait for the key.
- The in-memory contract for tests is in the adapter crate, behind the feature `fake`, and uses the adapter's own
  functions. The same steps run against it and against the real contract; the second run needs Foundry, so a
  plain `cargo test` skips it.
- Wallets follow the same rule in the pay page: NoirWallet and ZIP-321 are adapters behind one interface
  in `pay-page/wallets`.

`crates/core` is one crate more than the first layout had. Several crates need the trait, the chain
parameters, the secret file loader and the TLS provider; in `facilitator` they would make the adapter
depend on the service that uses it.

### The client inside `bsc-settle`

The whole surface is one write (`settle`), one contract read (`paymentOf`), receipts and the event `Settled` in them,
and what sending needs and what the start-up check reads: chain id, final block, account nonce, gas price, and the
contract's owner, settler and token. A reader without a settler key (`Payouts`) uses the reads alone, for
`verify-evidence`.

| | Narrow client (primary) | `alloy` (fallback) |
|---|---|---|
| Crates | `secp256k1` 0.33, `sha3` 0.10, `reqwest` 0.12 with `rustls-tls-webpki-roots-no-provider` | `alloy` `=2.9.0`, default features off, exactly `std, contract, provider-http, reqwest, reqwest-rustls-tls, signer-local, sol-types, rpc-types` |
| Packages added | 34 (36 in `Cargo.lock`) | 138 |
| Advisory exceptions | none | RUSTSEC-2026-0387 and RUSTSEC-2024-0436, each with its own reason |
| Our code | about 900 lines without tests | less |

The counts are packages added to a tree that already holds the Zcash pins, resolved for Linux on
2026-12-22.

- The narrow client's risk is our own encoding code next to a hot key. The contract bounds it: `settle`
  pays an invoice key at most once, under a daily cap, and only when the settler key calls. The encoding is tested
  against published vectors.
- The narrow client is built, so the fallback is not in use.
- If it is ever used, the fallback is replaced on a third `alloy` major, on an advisory in the signing
  path without a fix, or when it needs a Rust version the Zcash pins cannot follow.

### Contract tooling

Chosen on 2026-12-22:

- solc **0.8.39**, the latest 0.8 release. 0.9.0 is out, but OpenZeppelin's `pragma ^0.8.20` excludes it.
- OpenZeppelin Contracts **v5.6.1** (`5fd1781`). v5.7.0 is newer, but the latest report in the project's
  `audits` folder, also at tag v5.7.0, covers v5.6.
- Foundry v1.11.0 and forge-std v1.18.0 (`429be6e`). Foundry is the only contract tool.
- `evm_version = "cancun"`, explicit. A deployment on BSC testnet confirmed it on 2026-12-22
  ([spike note](../spikes/2026-12-22-bsc-testnet-evm-target.md)).

## Rejected

| Option | Reason |
|---|---|
| A bare token transfer as the link to BNB Chain | Nothing on the chain ties it to an invoice or stops a second payout. |
| BNB Attestation Service (BAS) | An attestation states that a payment happened; it does not pay the merchant or prevent a second payout. |
| ERC-8004 (agent identity) | It identifies agents. No rule of the spec needs an identity, and the payer should not get one. |
| Batching payouts | It would hide more of the timing, but adds state between the payment and the payout that can be lost or paid twice. |
| A main network | The service is custodial and new. Real value needs its own review and record. |

## Trade-offs

- **The facilitator is custodial.** It receives the ZEC and pays from its own float. A merchant trusts it
  to pay out.
- **It sees every payment**: amount, time, merchant and memo.
- **Its host will hold the viewing keys of its Zcash accounts and the settler key; the seed stays off the host.**
  Whoever controls the host sees the payments of those accounts, received and sent. They can pay registered
  merchants from the float for payments that never happened, within the daily cap. They can put their own address
  in new invoices, so that the ZEC of those payments goes to them. They cannot spend the ZEC already received.
- **Only the payer's Zcash address stays hidden.** The merchant's address and the amount of every payout are
  public on BSC. Time and amount can link a payout to a request that someone else observed. The nonce, its
  hash or the invoice key names its payout exactly (`spec/v1.md`, section 2.2). The facilitator can test the
  request digest against URLs it guesses.
- **No refunds.** A late, short or surplus payment is kept and reported. It cannot be returned, because the
  payment does not show who sent it.
- **Serving from the mempool is a risk of the merchant**, who is not paid out if the payment is not mined in
  time.
- The facilitator relies on [the Zcash source and the BSC node](../../README.md#who-is-trusted).

### One address per merchant

- Each merchant has one Zcash address, used for every payment, and buyers can learn it. The address alone does not
  show the shielded payments. Someone who records the chain now and can break that encryption later could, with the
  address, link those payments to the merchant. No claim of reduced exposure is made.
- Merchants on the same account share one incoming viewing key. The service holds the account's full viewing key,
  which reads payments to [all addresses on that account](../../crates/zcash-watch/tests/payment.rs) and also what
  the account sends.
- The [pay page](../../pay-page/core/invoice-source.ts) checks the address against the shop registry byte for byte.
  A merchant's address never changes in the database, so moving a merchant to its own account is not supported. It
  would need a new address in the registry, and every buyer who pinned the old one would have to pin the new one.

## Open before this is accepted

How a merchant integrates: the standard x402 facilitator interface, the `merchant serve` proxy, or both.
The spec's table assumes the proxy.
