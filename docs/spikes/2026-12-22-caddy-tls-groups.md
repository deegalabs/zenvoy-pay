# Spike: which key-exchange group Caddy selects

Question (#68): does Caddy v2.11.9 select X25519MLKEM768 when the client offers it?

Status: **answered**. Yes, with its default settings. A client that does not offer it gets X25519.

## Measured on 2026-12-22

Caddy v2.11.9, the image pinned in `deploy/images.env`, in a local container with `tls internal` (certificate from its
own local authority) and no other TLS setting. Client: OpenSSL 3.5.10, certificate checked against that authority.
Commands and raw output: [`spikes/network`](../../spikes/network/README.md), `caddy-client.sh` and `output/caddy.txt`.

| Client offers | Negotiated |
|---|---|
| X25519MLKEM768, then X25519 | TLS 1.3, X25519MLKEM768 |
| X25519, then X25519MLKEM768, a key share for each | TLS 1.3, X25519MLKEM768 |
| X25519, then X25519MLKEM768, a key share for X25519 only | TLS 1.3, X25519MLKEM768, after a second `ClientHello` |
| X25519MLKEM768 only | TLS 1.3, X25519MLKEM768 |
| X25519, secp256r1 | TLS 1.3, X25519 |
| secp256r1 only | TLS 1.3, secp256r1 |
| secp384r1 only, secp521r1 only, or X448 only | refused (`handshake failure`) |
| TLS 1.2 only | TLS 1.2, X25519 |
| X25519MLKEM768 only, over HTTP/3 | TLS 1.3, connects, so the group is X25519MLKEM768 |
| X25519MLKEM768, then X25519, a key share for the first only, over HTTP/3 | TLS 1.3, X25519MLKEM768 (see below) |
| X25519 only, over HTTP/3 | TLS 1.3, X25519 |

Caddy prefers the hybrid group even when the client lists it second.

OpenSSL does not print the group of a hybrid HTTP/3 connection. In that row Caddy accepted the first `ClientHello`, whose
only key share was for X25519MLKEM768. With `curves x25519`, the same client needed a second one and got X25519.

## What changes it

The `curves` option of the `tls` directive replaces the default list. With `curves x25519`, the client that offers the
hybrid group first gets X25519, and the client that offers only the hybrid group is refused.

With `curves x25519mlkem768 x25519 secp256r1`, both kinds of client get the same groups as with the default.

So leave `curves` out of the Caddyfile. If it is ever set, the list must include `x25519mlkem768`.

## Result

No setting is needed. The hybrid group protects the key exchange of a connection whose client offers it; certificates
and signatures stay classical. A client without the group still connects if it offers X25519 or secp256r1.

## What the smoke test must check

The compose smoke test of #87 must check this against the real Caddyfile, not the one used here: connect with
X25519MLKEM768 offered first, and fail unless the negotiated group is X25519MLKEM768. A successful connection alone proves
nothing, because Caddy falls back to X25519. The client must know the group: OpenSSL 3.5 or later, or rustls on
`aws-lc-rs`. OpenSSL 3.0 cannot offer it.

## Not shown

- The deployed site. Anything in front of Caddy that ends TLS, such as a CDN, chooses the group itself.
- A public certificate, or a browser as the client.

Every claim and its proof: [`evidence/PROOF.md`](../../evidence/PROOF.md).
