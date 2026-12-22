# Spike result: view-only accounts and UIVK-only decryption

Date: 2026-12-22. Network: Zcash testnet, through `testnet.zec.rocks:443`. Code: [`spikes/viewonly`](../../spikes/viewonly/README.md).

| Question | Result |
|---|---|
| 1. Do two accounts imported from UFVKs, with no seed, each detect an Ironwood output and give its memo? | **Pass** |
| 2. Does one Ironwood output decrypt with only the UIVK? | **Pass** |

Variant W (the block watcher) is confirmed: spike 1 meets its condition. Spike 2 meets the condition for the evidence command to use a published UIVK.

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
2. `scan` ran `sync::run` to the chain tip. Both outputs were detected and stored in `ironwood_received_notes`, with none in the Orchard and Sapling tables.
3. For each detected transaction, `scan` called `get_transaction` on lightwalletd, checked the txid and that the server's height is the scanned block's height, then called `decrypt_and_store_transaction` and `get_memo`.
4. `scan` fails unless each account has exactly one output, with a text memo, paid to the address `keygen` printed.

The output below is from a new database in a mount namespace where the home directory, and so the seed, was hidden. An earlier run, on a database imported before the payments, detected the same two outputs.

Facts the watcher depends on:

- **The scan alone does not give the memo.** After `sync::run` the memo column was empty for both notes. The watcher must fetch the full transaction and store it.
- **An address the database never issued is still detected.** The hosted payment went to diversifier index 7, computed outside the database.
- **Do not compare address strings from the database.** For a detected index the database records an address with every receiver the key has, so it contains a Sapling receiver whenever that index has a valid Sapling diversifier. The strings were equal for the two indexes paid here. By the source (`zcash_client_sqlite` 0.24.0, `wallet/orchard.rs`), that means neither index has a Sapling diversifier for these keys, a one-in-four outcome; the unequal case was not observed. A row that already exists for an index keeps its string. Compare the 43-byte Orchard receiver, or the account and the diversifier index.
- **Nothing below the birthday is scanned.** An account imported with a birthday above a payment does not see it. By default `import` takes the current tip rounded down to 100, so a late import needs `--birthday`.
- **The database is a viewing-key file.** It stores the UFVKs in clear text, and SQLite creates it with the process umask (0644 in the first run). The spike now creates a new database with mode 0600 but does not change the mode of an existing file. The watcher must do the first and refuse or correct the second.

## Spike 2: what ran

`uivk-decrypt` reads one UIVK file and a txid. It decodes the key with `UnifiedIncomingViewingKey::decode`, takes `.orchard()`, builds `orchard::keys::PreparedIncomingViewingKey::new(ivk)`, and for each action of `Transaction::ironwood_bundle()` calls `zcash_note_encryption::try_note_decryption` with `orchard::note_encryption::IronwoodDomain::for_action(action)`. That returns the recipient, the value and the memo.

- Run on the evidence payment with the seed and both UFVKs hidden, it returned the evidence address, 100000 zats and `spike evidence 1`.
- The hosted UIVK opened the hosted payment.
- Negative control: each UIVK opened 0 outputs of the other account's transaction.
- `zcash_keys` 0.18.1 writes the prefix `uivktest` (ZIP 316 Revision 0) for these keys. They hold a Sapling and an Orchard item; only the addresses are Orchard-only. `zcash_client_backend` and `zcash_client_sqlite` both require the `sapling` feature of `zcash_keys`, so an Orchard-only UIVK is not a feature switch. A test checks the prefix and that the file does not decode as a UFVK.

The printed index comes from `orchard::keys::IncomingViewingKey::diversifier_index`. Only the Ironwood bundle is tried. A verifier should compare receiver bytes rather than the re-encoded address string.

## Commands and output

Run on 2026-12-22 in a private mount namespace (`unshare -rm`) with an empty file system over `/home`. `h` held the two UFVK files and the new database; it was hidden before the `uivk-decrypt` commands, and `u` held the two UIVK files. The block leaves out the file listing, which showed mode 600 for `watch.sqlite` and both UFVK files.

```text
$ viewonly-spike import --host h --birthday 4771600
tip 4771724, birthday 4771600
account "hosted": source Imported { purpose: ViewOnly, key_source: None }
account "evidence": source Imported { purpose: ViewOnly, key_source: None }
exit 0
$ viewonly-spike scan --host h
account "hosted": source Imported { purpose: ViewOnly, key_source: None }
account "evidence": source Imported { purpose: ViewOnly, key_source: None }
scanned to Some(BlockHeight(4771724))
2 Ironwood output(s) detected, 0 in Orchard and Sapling
account hosted: txid a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c height 4771659 action 0 value 100000 zats, diversifier index 7 (diversifier fb20f35709a2abcbc53e4b), memo stored by the scan alone: false, memo after decrypt_and_store_transaction: spike hosted 1
account hosted: the database's address string equals the issued one: true
account evidence: txid ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc height 4771664 action 1 value 100000 zats, diversifier index 0 (diversifier e2a98f25014186ecec0606), memo stored by the scan alone: false, memo after decrypt_and_store_transaction: spike evidence 1
account evidence: the database's address string equals the issued one: true
SPIKE 1 PASS
exit 0
$ viewonly-spike uivk-decrypt --uivk u/evidence.uivk --txid ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc
txid ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc height 4771664: 1 output(s) opened
action 1: 100000 zats to utest1mqc3x8ecfuna4t66vqxftse5l84g2xk7dptsw9a2dh7rx655kggm323rsce3cd52d6pgfydyleqjnyuwwuxaxfy3dh469t2k3y49dra5 (diversifier index 0), memo: spike evidence 1
SPIKE 2 PASS
exit 0
$ viewonly-spike uivk-decrypt --uivk u/hosted.uivk --txid a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c
txid a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c height 4771659: 1 output(s) opened
action 0: 100000 zats to utest12nc75ezxdnj07c8rsetah4pkwgt8qgngyckg70ndyacnffcq2nky7nlgkuqq239kn978saf5wfd2gvlrryn25phggr4z0h6fqgxvxt43 (diversifier index 7), memo: spike hosted 1
SPIKE 2 PASS
exit 0
$ viewonly-spike uivk-decrypt --uivk u/evidence.uivk --txid a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c
txid a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c height 4771659: 0 output(s) opened
Error: no Ironwood output of this transaction opens with this UIVK
exit 1
$ viewonly-spike uivk-decrypt --uivk u/hosted.uivk --txid ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc
txid ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc height 4771664: 0 output(s) opened
Error: no Ironwood output of this transaction opens with this UIVK
exit 1
```

## Reproduce

Follow the steps in `spikes/viewonly/README.md` with new keys and two new payments. The keys of this run are not published, so a reader can look up the txids above but not decrypt them.

## Not covered

- Reorgs, restarts during a scan, a second scan of the same database, mempool detection, and more than one payment per account.
- Zero-value outputs and memos that are not text.
- Other lightwalletd servers, and a server that stops answering: the client sets no timeout.
- A UIVK with only an Orchard item, and Revision 2 keys: neither the prefix nor the decryption was tried. If the published evidence key should show nothing but Orchard-receiver payments, it needs the Orchard-only form; otherwise the evidence account must never issue a Sapling receiver.
- Decryption from committed transaction bytes (`--offline`), which also needs the mined height to select the consensus branch.
- `scan` does not compare the memos with the ones sent; they were compared by reading the output.
- The raw transaction and its height come from lightwalletd. The code does not verify that the block is in the best chain.
- TLS ran with the `ring` provider. The spike is its own workspace, so the product's CI does not build it.

Every claim and its proof: [`evidence/PROOF.md`](../../evidence/PROOF.md).
