# Spike: which key-exchange group the public BSC testnet RPC endpoints select

Question (#49): does any public BSC testnet RPC endpoint select X25519MLKEM768 when the client offers it first?

Status: **answered**. One working endpoint does. The endpoints under `bnbchain.org` do not: they answer with TLS 1.2 and
a classical group.

The repository does not name its RPC endpoints yet, so this covers the public ones we know of.

## Measured on 2026-12-22, 06:01 to 06:05 UTC

| Endpoint | Client offers X25519MLKEM768 first | Client does not offer it | `eth_chainId` |
|---|---|---|---|
| `bsc-testnet-rpc.publicnode.com:443` | TLS 1.3, X25519MLKEM768 | TLS 1.3, X25519 | 97 |
| `bsc-testnet-dataseed.bnbchain.org:443` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `bsc-testnet.bnbchain.org:443` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `bsc-prebsc-dataseed.bnbchain.org:443` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `data-seed-prebsc-1-s1`, `1-s2`, `1-s3` `.bnbchain.org:8545` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `data-seed-prebsc-2-s1`, `2-s2`, `2-s3` `.bnbchain.org:8545` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `bsc-rpc-public.chainpulse.cc:443` | TLS 1.3, X25519MLKEM768 | TLS 1.3, X25519 | HTTP 521, not usable |

TLS 1.2 has no hybrid group, so no client setting changes the `bnbchain.org` rows.

## How

- OpenSSL 3.5.10, `s_client -groups X25519MLKEM768:X25519:secp256r1`, then `-groups X25519:secp256r1`, certificate and host
  name checked.
- The first column repeated with rustls 0.23.49 on `aws-lc-rs`, the version in `Cargo.lock`: same version and group on
  every endpoint.
- `eth_chainId` over HTTPS.

## What follows

- The `tls12` feature of rustls in `Cargo.toml` has to stay while a `bnbchain.org` endpoint is in use. Without it, the
  two of them tried (`data-seed-prebsc-1-s1` and `2-s1`) closed the connection.
- The README may say that the RPC connection uses the hybrid group only if the endpoint in use selects it, by name and
  date. With a `bnbchain.org` endpoint it must say that the connection is classical.
- This is not a reason to choose a provider. The transactions sent and the chain data read are public. The caller's
  queries are not, but the provider sees those, and the caller's IP address, whatever the group.

## Not shown

- Which endpoint the product will use.
- That the answer holds over time: each endpoint can sit behind several servers, and each was read a few times in minutes.
