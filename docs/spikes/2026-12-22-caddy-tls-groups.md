# Spike: which key-exchange group Caddy selects

Question (#68): does Caddy v2.11.9 select X25519MLKEM768 when the client offers it?

Status: **answered**. Yes, with its default settings. A client that does not offer it gets X25519.

## Measured on 2026-12-22, 06:03 to 06:13 UTC

Caddy v2.11.9, the image pinned in `deploy/images.env`, in a local container with `tls internal` (certificate from its
own local authority) and no other TLS setting. Client: OpenSSL 3.5.10, certificate checked against that authority.

| Client offers | Negotiated |
|---|---|
| X25519MLKEM768, then X25519 | TLS 1.3, X25519MLKEM768 |
| X25519, then X25519MLKEM768, a key share for each | TLS 1.3, X25519MLKEM768 |
| X25519, then X25519MLKEM768, a key share for X25519 only | TLS 1.3, X25519MLKEM768, after a second `ClientHello` |
| X25519MLKEM768 only | TLS 1.3, X25519MLKEM768 |
| X25519, secp256r1 | TLS 1.3, X25519 |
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
and signatures stay classical, and a client without the group still connects.

## Not shown

- The deployed site. Anything in front of Caddy that ends TLS, such as a CDN, chooses the group itself.
- A public certificate, or a browser as the client.
