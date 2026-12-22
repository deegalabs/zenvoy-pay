# Spike: two public testnet lightwalletd servers

Question (#50): which two public testnet servers serve compact blocks and `GetTransaction` for a known txid?

Status: **answered**. Both servers below serve compact blocks and `GetTransaction`.

## Measured on 2026-12-22, 06:01 to 06:13 UTC

| | `testnet.zec.rocks:443` | `testnet.lwd.zfnd.org:443` |
|---|---|---|
| Software (`GetLightdInfo`) | lightwalletd v0.7.0 | [Zinder](https://zfnd.org/zinder-one-index-for-every-wallet-explorer-and-operator/) 0.43.0 |
| Node behind it | Zebra 8.0.0 | Zebra 8.0.0 |
| Chain, height | `test`, 4771832 | `test`, 4771832 |
| Compact blocks 4771659 to 4771664 | 6 of 6 | 6 of 6, same block hashes |
| `GetTransaction` `a98cece52a57cf262781b856e03a9cd43f591efc255355cf60c8963281d0b26c` | 9,166 bytes, height 4771659 | same bytes, same height |
| `GetTransaction` `ac10a39ff7b65ff75cff7f847585f95dfbb989513bb69b759b259b8a426534dc` | 9,166 bytes, height 4771664 | same bytes, same height |
| `GetTreeState` at 4771599 and 4771659 | answers | same bytes |
| `GetSubtreeRoots` | Sapling 6, Orchard 3, Ironwood 25 | same bytes |
| `GetLatestBlock` | answers | same height |
| TLS, client offers X25519MLKEM768 first | TLS 1.3, X25519MLKEM768 | TLS 1.3, X25519MLKEM768 |
| TLS, client does not offer it | TLS 1.3, X25519 | TLS 1.3, X25519 |

The two txids are the payments of the [view-only spike](2026-12-22-view-only-accounts-and-uivk.md). Both appear in the
compact blocks of both servers, with their Ironwood actions.

The compact blocks differ in one field: Zinder fills `fee` in each compact transaction except the coinbase, and lightwalletd leaves it out.
Everything else is equal, the shielded actions included, also when the request names every pool type.

## How

- gRPC calls over HTTP/2 with `curl`, certificate checked, to the methods named above; compact blocks come from
  `GetBlockRange`.
- Handshakes with OpenSSL 3.5.10 (`s_client -groups X25519MLKEM768:X25519:secp256r1`, then `-groups X25519:secp256r1`),
  certificate and host name checked.
- The hybrid handshake repeated with rustls 0.23.49 on `aws-lc-rs` and the `webpki-roots` 1.0.12 roots, the versions in
  `Cargo.lock`: same group on both.

## Tried and not usable

| Server | Result |
|---|---|
| `lightwalletd.testnet.cipherscan.app:443` | the certificate does not match the host name |
| `lightwalletd.testnet.electriccoin.co:9067` | the name does not resolve |
| `testnet.lightwalletd.com:9067` | no answer in 20 seconds |

## Result

`testnet.zec.rocks:443` stays the server in `params.rs`. `testnet.lwd.zfnd.org:443` is the second one.

## Not shown

- A wallet sync (`sync::run`) against the second server. Only the calls above ran there.
- Uptime, rate limits, or how either server behaves during a reorg. This is one reading, minutes long.
- Independence of the data: both run Zebra 8.0.0, so a fault in that version can affect both.
