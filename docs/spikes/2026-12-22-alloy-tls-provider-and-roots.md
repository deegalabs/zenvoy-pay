# TLS provider and trusted roots of the `alloy` HTTP client

- **Question** (#102): does `alloy` 2.9.0 use the TLS provider that this service installs, so that it offers
  X25519MLKEM768? Which certificate authorities does it trust?
- **Status:** answered for `alloy` 2.9.0 with the ADR-0001 features, `reqwest` 0.13.5 and `rustls` 0.23.49.
- **Measured:** 2026-12-22, against two public BNB testnet endpoints and two local servers.

## Answer

- **Provider: yes.** `alloy` uses the process default provider. With none installed, `reqwest` picks its own
  `aws-lc-rs` provider, which offered the same groups.
- **Roots: not the ones of ADR-0001.** By default the client trusts the certificate store of the operating
  system, and `SSL_CERT_FILE` or `SSL_CERT_DIR` changes it. A caller can fix this with its own `reqwest` client.
- **Plain HTTP: accepted.** Fixed roots alone do not stop an `http://` URL or a redirect to one. The client needs
  `https_only` and no redirects, and `no_proxy` against proxies from the environment.

## Provider

A local proxy read the ClientHello and the ServerHello.

| Process default provider | Endpoint | Groups offered | Negotiated |
|---|---|---|---|
| none installed | `bsc-testnet-rpc.publicnode.com` | X25519MLKEM768, secp384r1, X25519, secp256r1 | TLS 1.3, X25519MLKEM768 |
| `aws-lc-rs`, as `crates/core/src/tls.rs` installs it | same | same four | TLS 1.3, X25519MLKEM768 |
| X25519 only | same | X25519 | TLS 1.3, X25519 |
| none, or `aws-lc-rs` | `bsc-testnet-dataseed.bnbchain.org` | same four | TLS 1.2 |
| X25519 only | same | X25519 | handshake fails |

The X25519-only row is the control: the offer changed with the installed provider. The `bnbchain.org` endpoint
answered with TLS 1.2, where X25519MLKEM768 does not exist, so the group depends on the server too.

## Roots

| Client | `SSL_CERT_FILE` | Public endpoint | Local server, certificate from a test CA |
|---|---|---|---|
| `alloy` default | not set | works | refused |
| `alloy` default | the test CA | refused | **accepted**, also through `SSL_CERT_DIR` |
| own `reqwest` client, Mozilla roots | not set | works | not run |
| own `reqwest` client, Mozilla roots | the test CA | works | refused |
| own `reqwest` client, no roots | the test CA | refused | not run |

So whoever sets the environment of the process, or adds an authority to the host, can choose whom the default
client trusts. The narrow client of ADR-0001 compiles its roots in.

`reqwest::Client::builder().tls_certs_only(roots)`, passed to `ProviderBuilder::connect_reqwest`, fixes the
roots. The Mozilla roots came from the `webpki-root-certs` crate.

## Plain HTTP, redirects and proxies

Fixed roots only act when there is a TLS handshake. "Strict" adds `https_only(true)`,
`redirect(Policy::none())` and `no_proxy()`. Both clients had the test CA as their only root.

| Case, local servers | Fixed roots only | Strict |
|---|---|---|
| `https://` | works | works |
| `http://` | **works, in clear text** | refused (`BadScheme`) |
| `https://` that answers 307 to an `http://` address | **sends the request again, in clear text** | stops at the 307 |
| `HTTPS_PROXY` or `ALL_PROXY` set | goes through the proxy | direct |

The three settings were tested together, not one by one. With the Mozilla roots, the strict client also works
against the public endpoint. With an `https://` URL a proxy sees the host name, not
the content. With an `http://` URL it sees and can change everything, and so can the network in between.

## What follows for the fallback

1. Install the provider at start, as the service already does. The `reqwest` default gives the same offer today,
   but it is a choice of that crate and can change.
2. Do not use the default `alloy` connection. Build the client with all four settings: `tls_certs_only(roots)`,
   `https_only(true)`, `redirect(Policy::none())` and `no_proxy()`. Refuse an RPC URL that is not `https://`
   when the configuration is read, too, for a clearer error.
3. Test that the client refuses: a server whose certificate comes from an unknown authority, with
   `SSL_CERT_FILE` pointing at that authority; an `http://` URL; and a redirect to `http://`, where the second
   server must receive nothing.
4. Set a timeout. From its source, `reqwest` 0.13.5 has none by default; this was not tested.
5. This needs `webpki-root-certs` as a direct dependency. `alloy` exports the `reqwest` 0.13 that it uses, which
   would be in the tree next to the `reqwest` 0.12 of the narrow client if both are.

## Not shown

- Other platforms: the default root store of macOS and Windows works differently.
- WebSocket and IPC transports, which ADR-0001 does not enable.
- Later versions of `alloy`, `reqwest` or the endpoints.

## How

`spikes/alloy-fallback/run-tls.sh`; raw output in
[`output/tls.txt`](../../spikes/alloy-fallback/output/tls.txt).

Every claim and its proof: [`evidence/PROOF.md`](../../evidence/PROOF.md).
