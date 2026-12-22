# Spike: which key-exchange group the public BSC testnet RPC endpoints select

Question (#49): does any public BSC testnet RPC endpoint select X25519MLKEM768 when the client offers it first?

Status: **answered**. One working endpoint does. The endpoints under `bnbchain.org` do not: they answer with TLS 1.2 and
a classical group.

The product has no RPC endpoint configured yet, so this covers the public ones we know of.

## Measured on 2026-12-22

| Endpoint | Client offers X25519MLKEM768 first | Client does not offer it | `eth_chainId` |
|---|---|---|---|
| `bsc-testnet-rpc.publicnode.com:443` | TLS 1.3, X25519MLKEM768 | TLS 1.3, X25519 | 97 |
| `bsc-testnet-dataseed.bnbchain.org:443` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `bsc-testnet.bnbchain.org:443` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `bsc-prebsc-dataseed.bnbchain.org:443` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `data-seed-prebsc-1-s1`, `1-s2`, `1-s3` `.bnbchain.org:8545` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `data-seed-prebsc-2-s1`, `2-s2`, `2-s3` `.bnbchain.org:8545` | TLS 1.2, secp256r1 | TLS 1.2, secp256r1 | 97 |
| `bsc-rpc-public.chainpulse.cc:443` | TLS 1.3, X25519MLKEM768 | TLS 1.3, X25519 | HTTP 521, not usable |

TLS 1.2 has no hybrid group, and the `bnbchain.org` endpoints refuse a client that offers only TLS 1.3. No client setting
brings the hybrid group there.

An OpenSSL client that offers only X25519 gets `AES128-GCM-SHA256` from the `bnbchain.org` endpoints: RSA key exchange, with
no forward secrecy. rustls has no such cipher suite and offers secp256r1, so the product's client is not affected.

## How

Commands, probe code and raw output: [`spikes/network`](../../spikes/network/README.md).

- `tls.sh`: OpenSSL 3.5.10, `s_client -groups X25519MLKEM768:X25519:secp256r1`, then `-groups X25519:secp256r1`,
  certificate and host name checked.
- `rustls-probe`: the first column repeated with rustls 0.23.49 on `aws-lc-rs`, the version in `Cargo.lock`:
  same version and group on every endpoint.
- `eth_chainId` over HTTPS with `curl`.

## What follows

- The client needs TLS 1.2 while a `bnbchain.org` endpoint is in use: `rustls-probe` built without the `tls12` feature
  could not connect to any of the nine. The line in `Cargo.toml` is not a switch for it, because `tonic` turns the same
  feature on through `tokio-rustls`.
- The README may say that the RPC connection uses the hybrid group only if the endpoint in use selects it, by name and
  date. With a `bnbchain.org` endpoint it must say that the connection is classical.
- This is not a reason to choose a provider. The transactions sent and the chain data read are public. The caller's
  queries are not. Someone who records a classical connection may be able to read them later; the provider sees them, and
  the caller's IP address, whatever the group.

## Not shown

- Which endpoint the product will use.
- That the answer holds over time: each endpoint can sit behind several servers, and each was read a few times in minutes.

Every claim and its proof: [`evidence/PROOF.md`](../../evidence/PROOF.md).
