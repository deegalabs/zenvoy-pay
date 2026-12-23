# zcash-watch

Reads Zcash testnet payments with viewing keys only. No seed and no key that spends is read, held or derived
here. It is a library: the service does not call it yet, and no command runs it.

## The parts

| Part | What it does |
|---|---|
| `Wallet` | the wallet database `wallet.sqlite` in the data directory, kept by `zcash_client_sqlite`. It says how far it has scanned and which transactions pay one of its accounts: an id and a height, nothing else |
| `Lightwalletd` | the one client of a lightwalletd server, over TLS: the tip, one transaction, the mempool, the state an account starts from, and the sync of the wallet |
| `load_viewing_key` | reads the unified full viewing key of one account from a file |
| `read_payment` | what one transaction pays to one account, read from the bytes a server returned. It stores nothing, the memo included |

## Files

The wallet database holds the viewing keys in clear text. A viewing key shows every payment of its account.

- The wallet file is created with mode 0600. It, and what the database library leaves beside it, are refused when
  anyone but the owner can read them.
- A file that is not the wallet of this service is refused, and so is a write-ahead log without its wallet.
- A viewing key file holds the key as text, with or without one line feed after it, and nothing else. It has
  mode 0600 and is refused otherwise, like every secret file (see the root `README.md`).
- Only a key of the test network that reads the pool payments are made in is taken.

## Restart

The wallet keeps what it scanned. After a restart, `Wallet::open` opens the same file and the next sync goes on
from the stored height; a sync that was cut short has kept the blocks it had scanned. The wallet keeps every
transaction it ever found, so the caller keeps its own cursor for `detected_since`.

`detected_since` lists what is true now. A reorganisation of the chain can place a transaction at a height that
was scanned before, and the sync rewinds and scans again inside one call. A caller that must miss nothing asks
from a cursor below every height a reorganisation can still change, and handles each transaction id once.

## The birthday of an account

An account is imported once, with the height it is scanned from. Payments mined below that height are never
found. Choose the height of a block before the first address of the account was given to anyone: a lower
height only costs scan time, a higher one loses payments. `Lightwalletd::birthday` asks the server for the
state of the chain at the end of the block before that height. An account that is in the wallet cannot be
imported again, and neither can its key under another number.

## Scanning again

There is no call that scans a wallet again. To scan from the start, stop the process, move `wallet.sqlite` and
the file a stopped write can leave beside it (`wallet.sqlite-journal`) out of the data directory together, then open the
wallet, import each account with its birthday and sync. Keep the old files until the new wallet has reached the
tip.

## Limits

- The scanned height and the transactions found both come from the sync with one server. Nothing here compares
  two servers.
- `detected_since` returns every transaction above the cursor in one list.
- The sync over the network is tested against a server that does not answer; the scan itself is tested with
  blocks made in the tests. Test transactions are built in the tests and are not valid on any network.
