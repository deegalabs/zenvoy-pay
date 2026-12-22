# TLS provider and trusted roots of the `alloy` HTTP client

- **Question** (#102): does `alloy` 2.9.0 use the TLS provider that this service installs, so that it offers
  X25519MLKEM768? Which certificate authorities does it trust?
- **Status:** answered for `alloy` 2.9.0 with the ADR-0001 features, `reqwest` 0.13.5 and `rustls` 0.23.49.
- **Measured:** 2026-12-22, against two public BNB testnet endpoints and one local server.

## Answer

- **Provider: yes.** `alloy` uses the process default provider. With none installed, `reqwest` picks its own
  `aws-lc-rs` provider, which offered the same groups.
- **Roots: not the ones of ADR-0001.** By default the client trusts the certificate store of the operating
  system, and `SSL_CERT_FILE` replaces it. A caller can fix this with its own `reqwest` client.

## Provider

A local proxy read the ClientHello and the ServerHello.

| Process default provider | Endpoint | Groups offered | Negotiated |
|---|---|---|---|
| none installed | `bsc-testnet-rpc.publicnode.com` | X25519MLKEM768, secp384r1, X25519, secp256r1 | TLS 1.3, X25519MLKEM768 |
| the service's (`crates/core/src/tls.rs`) | same | same four | TLS 1.3, X25519MLKEM768 |
| X25519 only | same | X25519 | TLS 1.3, X25519 |
| none, or the service's | `bsc-testnet-dataseed.bnbchain.org` | same four | TLS 1.2 |
| X25519 only | same | X25519 | handshake fails |

The X25519-only row is the control: the offer changed with the installed provider. The `bnbchain.org` endpoint
answered with TLS 1.2, where X25519MLKEM768 does not exist, so the group depends on the server too.

## Roots

| Client | `SSL_CERT_FILE` | Public endpoint | Local server, certificate from a test CA |
|---|---|---|---|
| `alloy` default | not set | works | refused |
| `alloy` default | the test CA | refused | **accepted** |
| own `reqwest` client, Mozilla roots | not set | works | not run |
| own `reqwest` client, Mozilla roots | the test CA | works | refused |
| own `reqwest` client, no roots | the test CA | refused | not run |

So whoever sets the environment of the process, or adds an authority to the host, can choose whom the default
client trusts. The narrow client of ADR-0001 compiles its roots in.

The working setup is `reqwest::Client::builder().tls_certs_only(roots)` passed to
`ProviderBuilder::connect_reqwest`, with the roots of the `webpki-root-certs` crate.

The client also obeys `HTTPS_PROXY`: the provider runs used it to reach the local proxy. A proxy sees the host
name, not the content.

## What follows for the fallback

1. Install the provider at start, as the service already does. The `reqwest` default gives the same offer today,
   but it is a choice of that crate and can change.
2. Do not use the default `alloy` connection. Build the `reqwest` client with fixed roots, and call `no_proxy()`
   unless a proxy is wanted (`no_proxy()` was not tested here).
3. Test both: a server with a certificate from an unknown authority must be refused with `SSL_CERT_FILE` set.
4. This needs `reqwest` 0.13 and `webpki-root-certs` as direct dependencies, next to `reqwest` 0.12 of the
   narrow client if both are in the tree.

## Not shown

- Other platforms: the default root store of macOS and Windows works differently.
- WebSocket and IPC transports, which ADR-0001 does not enable.
- Later versions of `alloy`, `reqwest` or the endpoints.

## How

`spikes/alloy-fallback/run-tls.sh`; raw output in
[`output/tls.txt`](../../spikes/alloy-fallback/output/tls.txt).
