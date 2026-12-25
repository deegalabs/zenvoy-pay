# crates

| Directory | What it is for | State |
|---|---|---|
| `core` (`pay-core`) | what more than one crate needs: chain parameters, the invoice states, the settlement trait, the secret file loader and writer, the TLS provider, the checked data directory, the rate, the memo of a payment | written |
| `bsc-settle` | the settlement adapter for BNB Smart Chain; the only crate that may use EVM code | written |
| `facilitator` | the service: invoices, verification, serve once, the payout queue | the command `check`, for the settler key, the BSC node and the contract; the command `restored`, which is run after a restore of the database (see [`facilitator/README.md`](facilitator/README.md)); the database, merchants, issuing an invoice, and the watcher that syncs the wallet and moves invoices by what it found, as a library, with no command yet; and the API for merchants, with `POST /v1/invoices`, `POST /v1/invoices/read` and `POST /v1/verify`, as a library that listens on a loopback address, with no command that starts it yet |
| `zcash-watch` | view-only Zcash scanning and memo reading | a library: the wallet database, the lightwalletd client, a sync step that checks blocks before they are scanned, viewing key files and reading what one transaction pays; the watcher of `facilitator` calls it, and no command runs that yet. See [`zcash-watch/README.md`](zcash-watch/README.md) |
| `merchant-client` | canonical bytes of the request digest and of the API MAC, the decoder of the API key file, and the names and bodies of the API | written; `merchant init` decodes the key with it, and the API of `facilitator` reads its calls with it |
| `merchant` | the merchant command, with the reverse proxy `merchant serve` | `merchant init` writes the configuration and the key file (mode 0600; the key is read from standard input and never printed from there, and `merchant --help` names the arguments an error prints); `serve` is not written yet |
| `verify-evidence` | checks a published payment against its settlement | prints "not implemented yet" |

Known limits of the watcher in `facilitator`:

- Only one watcher may run on a database at a time. The lock on the data directory refuses a second
  process. Inside one process nothing refuses a second watcher: the command that starts it has to.
- `CONFIRMED` rests on what one chain source answers. A payout needs a second source that says the same first.
- While the source does not answer, the transactions the wallet lists can use the whole time of every step, and the
  known payments are not read again. Before a loop runs the steps, a step has to ask first for what was asked for
  longest ago, and to keep a part of its time for the known payments.
- A review is read a last time in the step that ends its watch. When that step stops after it wrote the heights and
  before this reading, no later step makes it and nothing is reported. The invoice stays `UNDER_REVIEW`. The loop
  has to let a step end before it stops, and a crash there needs the operator.
- A step that gets no usable chain tip changes nothing, so a stored `CONFIRMED` can be old. A payout may take an
  invoice only from a step that ran to its end a short time ago.
- When a step stops before it read the payments again, a payment that moved to a higher block, or left the chain,
  still counts from where it was, and its invoice can stay `CONFIRMED`, until a step runs to its end. The same
  condition for a payout covers it.
- One transaction on the wallet's list that can never be applied keeps the unpaid invoices of every merchant open.
  Before a loop runs the steps, the operator needs a way to set such a transaction aside.

When the clock of the `facilitator` ran ahead and was put right, its API refuses every call, and its log holds an error
with `accepted_ms`, the time the clock had reached, and `clock_ms`, the time now. No command helps with that yet. The
operator does one of these, with a clock that is right:

- Wait. Calls are accepted again once the clock is at most 60 seconds behind `accepted_ms`.
- When that is too far away, stop the service. Write a new key for every merchant into its file in the directory of the
  keys, and give it to the merchant. Then run `UPDATE accepted SET latest_ms = 0;` on the database, and start the
  service. The keys come first: the service has let go of the ids of calls it took for old, and it may accept no call
  twice. With an old key, a call that was accepted before can be accepted again, so every key changes, not only that
  of the merchant who asked. Rows of `seen_request` stay. Run the statement as the user of the service: the service
  refuses at its start files that another user left in its directory.

Either way, an invoice issued while the clock ran ahead keeps the time it was issued at. It counts for the daily limit
of its merchant until a day after that time, so a merchant that issued many of them is refused new invoices until
then.

`bsc-settle` is EVM-generic: its encoding, signing and calls hold nothing that only BSC has. Another EVM test
network that takes legacy transactions and supports the `cancun` EVM version needs a new decision record and:

- its values in `pay_core::params`, which holds one network today;
- its chain id in the two lists of allowed chains, in the adapter and in `contracts/script/TestnetOnly.sol`. They
  are in the code on purpose, and hold only BSC testnet and a local development node;
- a check of the gas limits and of the gas price ceiling;
- the same contract, deployed there.

The adapter trusts the latest block, which is acceptable only on a test network. A main network also needs a rule
for how many blocks to wait.
