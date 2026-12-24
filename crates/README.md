# crates

| Directory | What it is for | State |
|---|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the invoice states, the settlement trait, the secret file loader and writer, the TLS provider, the checked data directory, the rate | written |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code | written |
| `facilitator` | the service: invoices, verification, serve once, the payout queue | the command `check`, for the settler key, the BSC node and the contract; the database, merchants and issuing an invoice as a library, with no command or API yet |
| `zcash-watch` | view-only Zcash scanning and memo reading | a library: the wallet database, the lightwalletd client, a sync step that checks blocks before they are scanned, viewing key files and reading what one transaction pays; nothing in the service calls it yet. See [`zcash-watch/README.md`](zcash-watch/README.md) |
| `merchant-client` | canonical bytes of the request digest and of the API MAC, the decoder of the API key file and the wire types of the facilitator's API | written; `merchant` uses it |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` | `merchant init` writes the configuration and the key file (mode 0600; the key is read from standard input and never printed from there, and `merchant --help` names the arguments an error prints); `serve` asks the facilitator and forwards paid requests, see below |
| `verify-evidence` | checks a published payment against its settlement | prints "not implemented yet" |

`bsc-settle` is EVM-generic: its encoding, signing and calls hold nothing that only BSC has. Another EVM test
network that takes legacy transactions and supports the `cancun` EVM version needs a new decision record and:

- its values in `pay_core::params`, which holds one network today;
- its chain id in the two lists of allowed chains, in the adapter and in `contracts/script/TestnetOnly.sol`. They
  are in the code on purpose, and hold only BSC testnet and a local development node;
- a check of the gas limits and of the gas price ceiling;
- the same contract, deployed there.

The adapter trusts the latest block, which is acceptable only on a test network. A main network also needs a rule
for how many blocks to wait.

## `merchant serve`

A reverse proxy in front of your server. A request to a priced route reaches the server only after the
facilitator has answered `serve` for that request: its method, host, path, query and, unless the route says
otherwise, its body. It speaks plain HTTP/1.1 and ends no TLS, so put what ends TLS in front of it.

```sh
merchant serve --config merchant.toml
```

`merchant init` writes the first four lines. Add the rest:

```toml
facilitator = "https://facilitator.example"
key_id = "shop-key-id"
upstream = "http://127.0.0.1:8080"          # your server: http to a loopback address
key_file = "/home/shop/.config/merchant/api.key"
listen = "127.0.0.1:8402"
allowed_hosts = ["shop.example"]            # the Host a request must name, without a port

[[route]]
method = "GET"
path = "/report"                            # matched exactly; the query is free and is paid for
amount_zat = 100000
body = "bytes"                              # "not-part" if neither the price nor the response depends on it
# max_body_bytes = 1048576
# forward_headers = ["X-Order"]             # beyond Accept, Accept-Encoding, Accept-Language,
                                            # Content-Type and User-Agent
```

Caps and timeouts, with their defaults: `max_in_flight = 64`, `max_invoices_per_second = 10`,
`header_timeout_ms = 10000`, `body_timeout_ms = 30000`, `facilitator_timeout_ms = 10000`,
`upstream_timeout_ms = 30000`.

What you must know before you run it:

- **A request that pays nothing still costs you.** Each request to a priced route without a proof issues an
  invoice, and the facilitator limits how many invoices a merchant has open and issues in a day. Anyone who
  sends such requests can use them up, and then no buyer gets one until invoices close or the day ends.
  `max_invoices_per_second` slows this down and does not prevent it: limit clients in front of the proxy.
- **Your server takes the method and the path from the request line only.** A server or framework that lets a
  header, a query parameter or a body field replace them (method override, URL rewrite) serves another route
  than the one that was paid for.
- **Your server must not be reachable from outside.** Whoever reaches it directly pays nothing. Have it listen
  on a loopback address.
- The proxy re-frames every request and never passes the client's framing on.
- A path with a `.` or `..` segment, an empty segment (a trailing `/` too), a `\` or an encoded dot, slash or
  backslash is refused, on every route.
- When the facilitator has said `serve` and your server then fails, the payment is spent: the buyer gets 502
  with the payment answer.
