# Spike: two public testnet lightwalletd servers

Question (#50): which two public testnet servers serve compact blocks and `GetTransaction` for a known txid?

Status: **answered**. Both servers below serve compact blocks and `GetTransaction`.

## Measured on 2026-12-22

The values are those of [`output/lightwalletd.txt`](../../spikes/network/output/lightwalletd.txt).

| | `testnet.zec.rocks:443` | `testnet.lwd.zfnd.org:443` |
|---|---|---|
| Software (`GetLightdInfo`) | lightwalletd v0.7.0 | Zinder 0.43.0 |
| Node it names | varies: Zakura 1.10.1 in the recorded run, Zebra 8.0.0 or Zakura 1.10.1 in later calls | Zebra 8.0.0 |
| Chain | `test` | `test` |
| Compact blocks 4771659 to 4771664 | 6 of 6 | 6 of 6, same block hashes |
| `GetTransaction` `a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c` | 9,166 bytes, height 4771659 | same bytes, same height |
| `GetTransaction` `ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc` | 9,166 bytes, height 4771664 | same bytes, same height |
| `GetTreeState` at 4771599 and 4771659 | answers | same bytes |
| `GetSubtreeRoots` | Sapling 6, Orchard 3, Ironwood 25 | same bytes |
| `GetLatestBlock` | 4771902 | 4771903, asked some seconds later |
| TLS, client offers X25519MLKEM768 first | TLS 1.3, X25519MLKEM768 | TLS 1.3, X25519MLKEM768 |
| TLS, client does not offer it | TLS 1.3, X25519 | TLS 1.3, X25519 |

The two txids are the payments of the [view-only spike](2026-12-22-view-only-accounts-and-uivk.md). Both appear in the
compact blocks of both servers, with their Ironwood actions.

The compact blocks differ in one field: Zinder fills `fee` in each compact transaction except the coinbase, and
lightwalletd leaves it out. Everything else is equal, the shielded actions included. So code must not compare compact
blocks byte for byte between servers, and must not read `fee` from them.

`poolTypes` in `GetBlockRange`: both servers accept 1, 2, 3, 4, 5 and all five together, and both refuse 0 with
`invalid pool type requested`. For each accepted request the answers are equal apart from `fee`.

`testnet.zec.rocks` does not always name the same node. In 20 calls in a row at one height, 17 answered Zebra 8.0.0 and 3
Zakura 1.10.1 ([`output/lightwalletd-node.txt`](../../spikes/network/output/lightwalletd-node.txt)). So the name probably
stands for several servers, and two calls in a row can reach different ones: a later answer may come from a node that is a
block behind. The second server named Zebra 8.0.0 in all 20.

## How

Commands, probe code and raw output: [`spikes/network`](../../spikes/network/README.md). `run.sh` repeats all of it.

- `lightwalletd.py`: gRPC calls over HTTP/2 with `curl`, certificate checked, to the methods named above; compact blocks
  come from `GetBlockRange`.
- `tls.sh`: handshakes with OpenSSL 3.5.10 (`s_client -groups X25519MLKEM768:X25519:secp256r1`, then
  `-groups X25519:secp256r1`), certificate and host name checked.
- `rustls-probe`: the hybrid handshake repeated with rustls 0.23.49 on `aws-lc-rs` and the `webpki-roots` 1.0.12 roots,
  the versions in `Cargo.lock`: same group on both.

## Tried and not usable

| Server | Result |
|---|---|
| `lightwalletd.testnet.cipherscan.app:443` | the certificate does not match the host name |
| `lightwalletd.testnet.electriccoin.co:9067` | the name does not resolve |
| `testnet.lightwalletd.com:9067` | no answer in 20 seconds |

## Result

`testnet.zec.rocks:443` stays the server in `params.rs`. `testnet.lwd.zfnd.org:443` is the second one: a server
to change to by hand if the first is down, and a second source to compare an answer with. `params.rs` holds one server, so
the product does not switch by itself; using the second one means changing that value and building again.

## Not shown

- A wallet sync (`sync::run`) against the second server. Only the calls above ran there.
- `SendTransaction` and the mempool calls, on either server.
- Ranges longer than the six blocks above.
- Uptime, rate limits, or how either server behaves during a reorg. This is one reading, minutes long.
- Independence of the data: both servers answer from Zebra 8.0.0 at least some of the time, so a fault in that version can
  affect both. Which node gave each block or transaction above was not recorded.

Every claim and its proof: [`evidence/PROOF.md`](../../evidence/PROOF.md).
