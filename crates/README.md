# crates

| Directory | What it is for | State |
|---|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the invoice states, the settlement trait, the secret file loader and writer, the TLS provider, the checked data directory, the rate, the memo of a payment | written |
| `bootstrap` | the operator's tool: makes the seed and the folder of viewing keys. It runs on the operator's machine, and no image of the service may hold it | written: the commands `seed` and `keys` (see [`facilitator/README.md`](facilitator/README.md)) |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code | written |
| `facilitator` | the service: invoices, verification, serve once, the payout queue | the command `serve`, which runs the watcher, the payout worker and the API for merchants in one process, with the API on a loopback address; the command `check`, for the settler key, the BSC node and the contract; the command `restored`, which is run after a restore of the database, the command `refused-invoices`, which shows the invoices that it refused, the command `import-accounts`, which puts the viewing keys into the wallet, and the commands `merchant register` and `merchant new-key`, for the shops (see [`facilitator/README.md`](facilitator/README.md)); the command `clock-reset`, which is run after the clock was ahead (see below); the command `invoice`, which tells what became of one invoice; the calls of the API are `POST /v1/invoices`, `POST /v1/invoices/read` and `POST /v1/verify` |
| `zcash-watch` | view-only Zcash scanning and memo reading | a library: the wallet database, the lightwalletd client, a sync step that checks blocks before they are scanned, viewing key files, reading what one transaction pays, and putting accounts into the wallet, which `facilitator import-accounts` does. The watcher of `facilitator` calls it too. See [`zcash-watch/README.md`](zcash-watch/README.md) |
| `merchant-client` | canonical bytes of the request digest and of the API MAC, the decoder of the API key file, and the names and bodies of the API | written; `merchant` decodes the key and calls the API with it, and the API of `facilitator` reads its calls with it |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` | `merchant init` writes the configuration and the key file (mode 0600; the key is read from standard input and never printed from there, and `merchant --help` names the arguments an error prints); `serve` asks the facilitator and forwards paid requests, see below |
| `verify-evidence` | checks a published payment against its settlement | the Zcash half: it opens a payment with an incoming viewing key and shows the block, the value, the shop address and the nonce. The settlement is not looked at yet, so it never says that the two belong together, and every check ends with an error code. See [`evidence/README.md`](../evidence/README.md#verify-evidence) |

Known limits of the watcher in `facilitator`:

- Only one watcher may run on a database at a time. The lock on the data directory refuses a second
  process. Inside one process nothing refuses a second watcher: `facilitator serve` starts one.
- See [who is trusted](../README.md#who-is-trusted) for the limits of the Zcash source.
- A step asks for as many of the transactions the wallet lists, and of the known payments, as its time allows
  (`LISTED_LIMIT`, `STEP_LIMIT` and `QUESTION_LIMIT` in `facilitator/src/sync.rs`). An invoice whose payments need
  more time than a step has for them is not read whole, and can be delayed for as long as the source is that slow.
  What waits may be in no report, so the service logs how many a step left.
- An invoice keeps its payments in the order in which they are stored, and only so many (`spec/v1.md`, section 1). So
  one in time can be left out. It does not count, and not every call reports it.
- What was applied while the wallet did not have the account of a merchant stays among the transactions to ask for,
  until it was applied with every account or the wallet no longer lists it. When a step cannot read all of these, the
  decided height stays below the lowest one that was left, and it can be lower than after the step before. The unpaid
  invoices of every merchant can then stay open for longer, and none is closed early. A merchant that has as many open
  as it may have gets no new one for as long. When the decided height falls below the deadline of an invoice that the
  scan had passed, a payment that a call first finds in the mempool counts as found, as described below for a
  transaction that is listed in another block. From the mempool it is served only while the chain tip is below the
  deadline.
- A review is read a last time in the step that ends its watch. A step writes the heights twice: before it applies the
  wallet's list and after. When it stops after the second time and before this reading, the next step does not make it
  and nothing is reported. The invoice stays `UNDER_REVIEW` until a new payment, or a scan that went back, has it read
  again. `facilitator serve` lets a step end before it stops. After a crash or a kill there, the operator has to look at
  the invoice. The same holds for a payment that the wallet finds after the watch of its review ended: when the step
  stops at that point, the review keeps its state although the payments may be enough. The last reading also moves
  nothing when one payment of the invoice cannot be read in it, even one that is not needed. The step reports that
  payment, and the review keeps its state although the others may be enough.
- An invoice that is `EXPIRED` stays so. When a reorganisation, or another wallet file, brings a payment in time into the
  chain after the scan passed the lifetime of the invoice, the step reports it, and a person has to settle it. The
  report says `after_expired`, or `over_bound` when the invoice has as many payments as are kept for one.
- After the scan passed the lifetime of an invoice, a payment that cannot be read holds it until the payment was missed
  twice since it was last read. Then what was read before decides, when the wallet scans the account of the merchant. An
  invoice in which no payment was found is closed, and an open one goes to a review when its payments give a reason for
  it. A payment on the step's list is missed when its invoice had its turn in a step and it has no stored reading
  numbered at or after the step's first write, also when that step had no time left to ask for it. So a reorganisation
  that the wallet follows only after that can leave a paid invoice `EXPIRED`.
- An invoice that was paid in full and in time by what was read last stays `SEEN` while one of its payments cannot be
  read, or while the source goes on to name a block in which the wallet does not list it any more. It counts for the
  most that its merchant may have open. The steps report the payment, and a person has to look at it. When the source
  answers that the payment is gone and the wallet no longer lists it, that is a reading, and the invoice can go to a
  review.
- A stored `CONFIRMED` is not enough for a payout. A step that gets no usable chain tip changes nothing, and one that
  wrote new heights may not have read the payments again yet. The payout has to read them itself, in the step that
  queues it (rule F4), a short time after a step wrote its heights and not while the wallet is stopped.
- A payout that is signed is not dropped. When it could not be given to the settlement adapter yet, because the watcher
  was not ready, its chain tip was too old or the contract gave no answer, it is given later without asking for the
  payment again. That wait has no limit, and the payment can have left the chain by then. The merchant is paid once all
  the same.
- The first write of a step takes an invoice back from `CONFIRMED` when the payments that the wallet still lists where
  they were read, and deep enough, do not reach the amount any more. The step may stop there. The invoice is
  `CONFIRMED` again when a later step or a call has read its payments, and enough of them are in time and deep.
- Every step reads the wallet's whole list and stores it, so a step takes longer the more transactions the wallet ever
  found.
- After the wallet file was replaced, what is stored is of the old one until a step has written the heights and the list
  of the new one. So replace it only while the service is stopped: `facilitator serve` then waits for a good turn of the
  watcher before it answers calls or begins a payout.
- The wallet file must hold the keys that the addresses of the shops come from. `import-accounts` and
  `merchant register` compare them. The watcher does not. With another key under the same account
  number it sees no payment of that shop. It closes as unpaid the invoices in which no payment was found and that were
  issued at the birthday of that account or later.
- While a step reads a transaction that the wallet lists in another block than before, the decided height is below
  that block. When that is below the deadline of an invoice, although the scan had passed it, a payment that a call
  first finds in the mempool then counts as found. From the mempool it is served only while the chain tip is below the
  deadline. The invoice does not expire, and can go to `UNDER_REVIEW`. Payments in time that reach the amount take it
  out of there when a step or a call can read all of its payments before its watch ends.
- One transaction on the wallet's list that can never be applied keeps the unpaid invoices of every merchant open.
  The operator has no way yet to set such a transaction aside.

When the clock of the `facilitator` ran ahead and was put right, its API refuses calls that carry the right time for
as long as the clock is more than 60 seconds behind the time it had reached, and its log holds an error with
`accepted_ms`, the time the clock had reached, and `clock_ms`, the time now. The operator does one of these, with a
clock that is right:

- Wait. Calls with the right time are accepted again once the clock is at most 60 seconds behind `accepted_ms`.
- When that is too far away, stop the service. Give every merchant a new key with `facilitator merchant new-key`, and
  take each file to its merchant. Then run this as the user of the service, and start the service:

  ```
  facilitator clock-reset --data-dir <PATH> --merchant-keys-dir <PATH>
  ```

  The keys come first: the service has let go of the ids of calls it took for old, and it may accept no call twice.
  With an old key, a call that was accepted before can be accepted again, so every key changes, not only that of the
  merchant who asked.

The command leaves the time as it is and says why when the database holds a call that was accepted under one of the
keys, whichever merchant had it then. It names the files of the keys that the service would not start with, all at
once when every file holds a valid key and no two hold the same. When there are none and nothing else stops it, it
names the files of all other keys that were used. It cannot see that a key is old when no call was accepted under it.
It also leaves the time when the clock is not behind, or when no call was ever accepted.

Versions before 9 of the database did not hold the keys of accepted calls. The command does not upgrade such a
database, and refuses it. When a call was accepted before the upgrade, it refuses the database after it too, for good:
it cannot tell which keys are old, and with an old key a call could be accepted twice. Then the operator has to wait as
above, and must not move a key from one merchant to another.

After the command, the service does not start with a key that a call was accepted under before, so do not put an old
file back. It never starts with a key that a call of another merchant was accepted under, so give no key to a second
merchant. The command prints this, with times in Unix milliseconds and merchants by the numbers of their rows:

```
accepted time before: 1800864000000
keys checked: 3
merchant 1: 2 invoices issued after now, the latest at 1800863990000
```

When the list was lost or could not be printed, run the command again before the service starts, with the new keys
still in place: it changes nothing more and prints the list, with 0 as the time before. An invoice whose time has come
since is not in it any more.

Either way, an invoice issued while the clock ran ahead keeps the time it was issued at. It counts for the daily limit
of its merchant until a day after that time. So a merchant that issued many of them is refused new invoices until
enough of them are a day old for the count to be below the limit again. The list holds the merchants with invoices
issued later than the clock of that run, also one that is below its limit. An invoice that is not in it any more can
still count for the limit. The one way out is a higher `daily_count_cap` for that merchant, and no command sets it yet.

`bsc-settle` is EVM-generic: its encoding, signing and calls hold nothing that only BSC has. Another EVM test
network that takes legacy transactions and supports the `cancun` EVM version needs a new decision record and:

- its values in `pay_core::params`, which holds one network today;
- its chain id in the two lists of allowed chains, in the adapter and in `contracts/script/TestnetOnly.sol`. They
  are in the code on purpose, and hold only BSC testnet and a local development node;
- a check of the gas limits and of the gas price floor and ceiling;
- the same contract, deployed there.

The settlement adapter reads the contract in a final block and uses finalized state and the node's receipt to decide
what became of a transaction. That rests on the payout chain's own rule for final blocks and on one node's word for
which block that is. A main network needs a second look at both.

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
# pay_page_origin = "https://pay.example"   # the one page that may read invoices here, see below

[[route]]
method = "GET"
path = "/report"                            # matched exactly; the query is free and is paid for
amount_zat = 100000
body = "bytes"                              # "not-part" if neither the price nor the response depends on it
# max_body_bytes = 1048576                  # default: this, and 0 for GET, HEAD, OPTIONS and DELETE
# forward_headers = ["X-Order"]             # beyond Accept, Accept-Encoding, Accept-Language,
                                            # Content-Type and User-Agent
```

Caps and timeouts, with their defaults: `max_connections = 512`, `max_in_flight = 64`,
`max_invoices_per_second = 10`, `max_verifies_per_second = 20`, `max_reads_per_second = 10`,
`connection_timeout_ms = 60000`, `header_timeout_ms = 10000`, `body_timeout_ms = 10000`,
`write_timeout_ms = 60000`, `facilitator_timeout_ms = 10000`, `upstream_timeout_ms = 30000`.

- `max_connections` is how many clients are held at once; the next one waits. It is lowered at start, with a
  line in the log, to what the limit of open files (`ulimit -n`) leaves beside two for each request in
  flight, and the proxy does not start when that leaves none.
- `max_in_flight` counts requests that have arrived whole: an invoice, a payment being checked and forwarded, or a
  read for the pay page. Reads take at most half of it, or the one there is when it is 1.
- Request bodies, those still arriving included, hold at most `max_in_flight` times the largest `max_body_bytes`
  of your routes (64 MiB at the defaults); over that, a request with a body gets 503. Bodies of the pay page's
  reads have a budget apart, 128 bytes for each of `max_connections`. The memory of the process
  runs above that figure: each connection also reads through a buffer of up to 16 KiB, and a body may be kept in
  more room than its length. With the defaults and 511 connections whose bodies never end, the whole process was
  measured at 83 to 144 MiB, up to 2.3 times that figure ([debug
  build](../docs/spikes/2026-12-24-merchant-serve-memory.md)). Answers that buyers have not taken yet come on
  top: up to 10 MiB each, for up to `write_timeout_ms`.
- Over `max_verifies_per_second`, a request with a proof gets 503 and nothing is asked of the facilitator.
- Over `max_reads_per_second`, the pay page gets 503 and nothing is asked of the facilitator. The facilitator has a
  limit of its own for each merchant, 10 per second by default after the first 60.
- `write_timeout_ms` is the time a client has to take an answer.
- `connection_timeout_ms` is how long a connection takes new requests. After it, the request in progress is
  answered and the connection closed, so a client that keeps asking does not keep its place among
  `max_connections`. A client can still open new ones: limit connections per client in front of the proxy.
- After the proxy has closed a connection it reads and discards what the client still sends, for 2 s, and the
  connection keeps its place until then or until the client closes it. A paid answer is cut short, with the
  payment spent, if the client does not take it within `write_timeout_ms`, or if it sends more on that
  connection after those 2 s and before it has the whole answer.

With `pay_page_origin`, the proxy also answers `POST /.zenvoy/v1/invoice`, where the page that shows an invoice to its
payer asks for it by its nonce (`spec/v1.md`, section 4). The proxy signs the question, so the page needs no key, and
passes on what the facilitator answered. Browsers let only a page of that origin read the answer. Write the origin as
a browser does: `https` to a name, or either of `https` and `http` to a loopback address, with nothing after the host
and port, not even a `/`. Without the setting there is no such route.

Who can change the configuration or the key file decides where your money goes. Neither group nor others may
write the configuration, it must belong to root or to the user running the proxy, and every folder on the way
to either file, through links too, must be one that only those two can rename things in (or sticky).

What you must know before you run it:

- **Request bodies share one budget.** A client that pays nothing can fill it with bodies it never finishes,
  and then requests with a body get 503 for as long as it keeps sending them; each is ended after
  `body_timeout_ms`, and it can open new ones. Requests with no body are not affected. Limit clients, or the
  rate of their uploads, in front of the proxy.
- **A request that pays nothing still costs you.** Each request to a priced route without a proof issues an
  invoice, and the facilitator limits how many invoices a merchant has open and issues in a day. Anyone who
  sends such requests can use them up, and then no buyer gets one until invoices close or the day ends.
  `max_invoices_per_second` slows this down and does not prevent it: limit clients in front of the proxy.
- **The cap on payment checks is shared by everyone.** `max_verifies_per_second` counts every request with a
  proof, made up or not, so anyone who sends enough of them makes buyers get 503. Nothing is spent and a buyer
  can try again. Limit clients in front of the proxy.
- **The pay page's reads have no key and one cap for everyone.** `pay_page_origin` binds browsers only: any program
  can call the route. It learns nothing without a nonce, but enough calls use up `max_reads_per_second`, and then the
  page of every buyer gets 503 until they stop. Payments have a cap of their own per second, but share
  `max_connections` and `max_in_flight` with the reads, which leave them half of `max_in_flight` unless it is 1.
  Limit clients in front of the proxy.
- **Your server takes the method and the path from the request line only.** A server or framework that lets a
  header, a query parameter or a body field replace them (method override, URL rewrite) serves another route
  than the one that was paid for.
- **No route may vary its price or its content by a header the proxy forwards**, `Content-Type` and your
  `forward_headers` included: the payment is not for them, so the buyer chooses them freely.
- **Your server must honour `Content-Length` on every method.** A route takes no body on `GET`, `HEAD`,
  `OPTIONS` and `DELETE` (400) unless it sets `max_body_bytes`.
- **Your server must not be reachable from outside.** Whoever reaches it directly pays nothing. Have it listen
  on a loopback address.
- The proxy re-frames every request and never passes the client's framing on. Each goes over its own
  connection, opened before the payment is checked and left unused unless the answer is `serve`; a server that
  cannot be reached is a 503 and the payment is not spent.
- The proxy alone says what may be cached: it answers `Cache-Control: no-store`. Of your server's headers only
  these reach the buyer, and every other one is dropped, your own included: `Accept-Ranges`,
  `Access-Control-Allow-Credentials`, `Access-Control-Allow-Origin`, `Access-Control-Expose-Headers`, `Allow`,
  `Content-Disposition`, `Content-Encoding`, `Content-Language`, `Content-Range`, `Content-Security-Policy`,
  `Content-Type`, `ETag`, `Last-Modified`, `Link`, `Location`, `Referrer-Policy`, `Retry-After`, `Set-Cookie`,
  `Strict-Transport-Security`, `Vary`, `WWW-Authenticate`, `X-Content-Type-Options` and `X-Frame-Options` (and
  `Content-Length` on `HEAD`). One that your `Connection` header lists is dropped too.
- An answer of your server over 10 MiB is not passed on: the buyer gets 502.
- A path with a `.` or `..` segment, an empty segment (a trailing `/` too), a `\` or an encoded dot, slash or
  backslash is refused, on every route.
- An invoice whose time to pay is over is not offered again. A buyer whose payment is still on its way then gets
  503, with `facilitator=closed-invoice` in the log, and not a 402 to pay a second time. It sends the same proof
  again, while the facilitator still takes that proof (`spec/v1.md`, section 2.4): a payment mined in time is
  then served.
- When the facilitator has said `serve` and your server then fails, the payment is spent: the buyer gets 502
  with the payment answer.
