# viewonly spike (M1, testnet only)

Throwaway code. It is a standalone crate with its own lockfile and is never imported by the product.
It answers two questions at the pinned versions in `Cargo.toml`:

1. Do two accounts imported from UFVKs, with no seed, detect one Ironwood output each and give its memo?
2. Does one Ironwood output decrypt with only the UIVK?

## Pass lines

| Spike | Command | Pass |
|---|---|---|
| 1 | `scan` | each account has exactly one Ironwood output, with a text memo, paid to its printed address, and the command prints `SPIKE 1 PASS` |
| 2 | `uivk-decrypt` | an Ironwood output opens and the command prints `SPIKE 2 PASS` |

`scan` does not know the memos that were sent. Compare the printed ones.

## Run

Keep both directories outside the repository. `OFF` holds the seed; `HOST` stands for the server and
holds only viewing keys. Only `keygen` reads or writes `OFF`. Files are created with mode 0600. The database in `HOST` also stores the UFVKs in clear text.

```sh
cargo run --release -- keygen --offhost "$OFF" --host "$HOST"   # prints the two addresses
cargo run --release -- import --host "$HOST"                    # before the payments; later, add --birthday <height>
# send one testnet payment, with a distinct memo, to each address; wait until they are mined
cargo run --release -- scan --host "$HOST"
cargo run --release -- uivk-decrypt --uivk "$HOST/evidence.uivk" --txid <txid>
```

A viewing key reveals the account's payments. Do not commit, paste or log the files in `HOST`.
