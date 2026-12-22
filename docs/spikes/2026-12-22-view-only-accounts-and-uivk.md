# Spike result: view-only accounts and UIVK-only decryption

Date: 2026-12-22. Network: Zcash testnet, through `testnet.zec.rocks:443`. Code: [`spikes/viewonly`](../../spikes/viewonly/README.md).

| Question | Result |
|---|---|
| 1. Do two accounts imported from UFVKs, with no seed, each detect an Ironwood output and give its memo? | **Pass** |
| 2. Does one Ironwood output decrypt with only the UIVK? | **Pass** |

Spike 1 meets the condition for the block watcher (Variant W). Spike 2 meets the condition for the evidence command to use a published UIVK.

## Versions

`zcash_client_backend` 0.26.0, `zcash_client_sqlite` 0.24.0, `zcash_keys` 0.18.1, `orchard` 0.17.0, `zcash_primitives` 0.32.1, `zcash_protocol` 0.12.1, Rust 1.99.1. The full set is in `spikes/viewonly/Cargo.lock`.

## Payments

Each payment is 100000 zats (0.001 TAZ) to an Orchard-only unified address.

| Account | Address used | Txid | Height | Ironwood action | Memo read |
|---|---|---|---|---|---|
| hosted | diversifier index 7 | `a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c` | 4771659 | 0 | `spike hosted 1` |
| evidence | diversifier index 0 | `ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc` | 4771664 | 1 | `spike evidence 1` |

The memos are the ones requested from the sender.

## Spike 1: what ran

1. `import` created an empty database and called `import_account_ufvk` with `AccountPurpose::ViewOnly` for each UFVK. The database reports both accounts as `Imported { purpose: ViewOnly }`.
2. `scan` ran `sync::run` to the chain tip. Both outputs were detected and stored in `ironwood_received_notes`; the Orchard and Sapling tables stayed empty.
3. For each detected transaction, `scan` called `get_transaction` on lightwalletd, then `decrypt_and_store_transaction`, then `get_memo`.

It ran twice: once after the payments on a database imported before them, and once on a new database, in a mount namespace where the home directory, and so the seed, was hidden.

Facts the watcher depends on:

- **The scan alone does not give the memo.** After `sync::run` the memo column was empty for both notes. The watcher must fetch the full transaction and store it.
- **An address the database never issued is still detected.** The hosted payment went to diversifier index 7, computed outside the database.

## Spike 2: what ran

`uivk-decrypt` reads one UIVK file and a txid. It decodes the key with `UnifiedIncomingViewingKey::decode`, takes `.orchard()`, builds `orchard::keys::PreparedIncomingViewingKey::new(ivk)`, and for each action of `Transaction::ironwood_bundle()` calls `zcash_note_encryption::try_note_decryption` with `orchard::note_encryption::IronwoodDomain::for_action(action)`. That returns the recipient, the value and the memo.

- Run on the evidence payment with the seed and both UFVKs hidden, it returned the evidence address, 100000 zats and `spike evidence 1`.
- The hosted UIVK opened the hosted payment.
- Negative control: each UIVK opened 0 outputs of the other account's transaction.
- `zcash_keys` 0.18.1 writes the prefix `uivktest` (ZIP 316 Revision 0) for these keys. They hold a Sapling and an Orchard item, because the crate enables the `sapling` feature; only the addresses are Orchard-only. A test checks that the file does not decode as a UFVK.

## Reproduce

Follow the steps in `spikes/viewonly/README.md` with new keys and two new payments. The keys of this run are not published, so the txids above can be looked up but not decrypted by a reader.

## Not covered

- Reorgs, restarts during a scan, mempool detection, and more than one payment per account.
- Other lightwalletd servers.
- A UIVK with only an Orchard item, neither its prefix nor its decryption. If the published evidence key should show nothing but Orchard-receiver payments, it needs that form.
- `scan` prints `SPIKE 1 PASS` when each account has an output; it does not compare memos. The memos in the table were compared by reading the output.
- In both spikes the raw transaction comes from lightwalletd. The code checks that its txid is the one requested; it does not verify that the block is in the chain.
