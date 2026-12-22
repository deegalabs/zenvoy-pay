# Probes for the `alloy` fallback

The programs and raw output behind two spike notes about `alloy` 2.9.0, the fallback client in
[ADR-0001](../../docs/adr/0001-scope.md). Nothing here is part of the product or its workspace.

| Script | Output | Note |
|---|---|---|
| `run-tls.sh` | `output/tls.txt` | [TLS provider and roots](../../docs/spikes/2026-12-22-alloy-tls-provider-and-roots.md) |
| `run-ct.sh` | `output/ct.txt`, `output/neg-disassembly.txt` | [Reach of RUSTSEC-2026-0387](../../docs/spikes/2026-12-22-alloy-signer-timing-advisory.md) |

`run-tls.sh` needs Python 3, OpenSSL and network access; it calls two public BNB testnet endpoints with
`eth_chainId`. `run-ct.sh` needs Docker for the `valgrind` image and builds the probe four times. Both use
the Rust toolchain of the repository and write to `CARGO_TARGET_DIR` if it is set.

`ct` signs with a fixed test value in the source. It is not a key of anyone and never held funds.

Dependency scanners report this lock file for the two advisories that the second note is about. No product build
uses it.
