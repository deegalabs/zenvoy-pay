# Network spikes (M1, testnet only)

Throwaway code, never imported by the product. It measures public testnet endpoints and a local Caddy container. It uses no
key and sends no transaction.

| File | What it does | Output | Note |
|---|---|---|---|
| `lightwalletd.py` | calls two lightwalletd servers and compares the answers | `output/lightwalletd.txt`, `output/lightwalletd-node.txt` | [testnet servers](../../docs/spikes/2026-12-22-testnet-lightwalletd-servers.md) |
| `tls.sh` | OpenSSL handshakes with each endpoint | `output/tls-openssl.txt` | [testnet servers](../../docs/spikes/2026-12-22-testnet-lightwalletd-servers.md), [BSC RPC](../../docs/spikes/2026-12-22-bsc-rpc-tls-groups.md) |
| `rustls-probe/` | the same handshake with the product's rustls, with and without TLS 1.2 | `output/tls-rustls.txt` | the same two |
| `caddy-client.sh` | OpenSSL handshakes with the pinned Caddy image, under three `curves` settings | `output/caddy.txt` | [Caddy](../../docs/spikes/2026-12-22-caddy-tls-groups.md) |
| `run.sh` | runs all of it, `eth_chainId` on each BSC endpoint, and the lightwalletd servers that were not usable | also `output/bsc-chain-id.txt` and `output/not-usable.txt` | |

## Run

```sh
spikes/network/run.sh
```

It needs docker, cargo and curl, and overwrites `output/`. The answers come from public servers, so a later run can differ.

`<NULL>` or `(NONE)` in the OpenSSL output means that the handshake failed. OpenSSL prints no group for a hybrid
HTTP/3 connection.
