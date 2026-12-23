# zcash-watch

Reads Zcash testnet payments with viewing keys only. No seed and no key that spends is read, held or derived
here. It is a library: the service does not call it yet, and no command runs it.

## The parts

| Part | What it does |
|---|---|
| `Wallet` | the wallet database `wallet.sqlite` in the data directory, kept by `zcash_client_sqlite`. It says how far it has scanned and which transactions pay one of its accounts: an id and a height, nothing else |
| `Lightwalletd` | the one client of a lightwalletd server, over TLS: the tip, one transaction, the mempool, and the state an account starts from |
| `load_viewing_key` | reads the unified full viewing key of one account from a file |
| `read_payment` | what one transaction pays to one account, read from the bytes a server returned. It stores nothing, the memo included |

## Files

The wallet database holds the viewing keys in clear text. A viewing key shows every payment of its account.

- The wallet file is created with mode 0600. It, and what the database library leaves beside it, are refused when
  anyone but the owner can read them.
- A file that is not the wallet of this service is refused, and so is a write-ahead log without its wallet. A journal
  without its wallet (`wallet.sqlite-journal`) is not: a new wallet is made and the journal is removed.
- A viewing key file holds the key as text, with or without one line feed after it, and nothing else. It has
  mode 0600 and is refused otherwise, like every secret file (see the root `README.md`).
- Only a key of the test network that reads the pool payments are made in is taken.

## Restart

The wallet keeps what it scanned. After a restart, `Wallet::open` opens the same file and `fully_scanned`
gives the stored height; the caller gives `Wallet::scan` the state of the chain at that height to go on from
it. The caller keeps its own cursor for `detected_since`.

`detected_since` lists what is true now. A reorganisation of the chain can place a transaction at a height that
was scanned before, move one that was listed to another height, or take a listed one out of the chain. A caller
that must miss nothing asks from a cursor below every height a reorganisation can still change, keeps for each
transaction id the height it last handled, and reads the transaction again whenever the listed height differs
from it.

Importing an account can empty this list and lower `fully_scanned` until the blocks are scanned again; the
caller then starts from a cursor below the new birthday.

## The birthday of an account

An account is imported once, with the height it is scanned from. Payments mined below that height are never
found. Choose the height of a block before the first address of the account was given to anyone: a lower
height only costs scan time, a higher one loses payments. `Lightwalletd::birthday` asks the server for the
state of the chain at the end of the block before that height, and takes only a state of the test network at
that block whose trees can be read. What the state holds is the word of that server: nothing here compares it
with anything, and a state with empty trees is taken. An account that is in the wallet cannot be imported again, and neither can its key under another
number.

## Scanning again

There is no call that scans a wallet again. To scan from the start, stop the process, move `wallet.sqlite` and
the file a stopped write can leave beside it (`wallet.sqlite-journal`) out of the data directory together, then
open the wallet, import each account with its birthday and scan. Keep the old files until the new wallet has reached the
tip.

## Limits

- Nothing here downloads blocks: `Wallet::scan` takes blocks its caller has at hand, and the caller answers for
  them. The step that asks a server for blocks and checks each one is not written yet.
- Nothing here takes back what a scan stored: the wallet has no call that rewinds it after a reorganisation. The
  step that downloads blocks has to add it.
- `Wallet::scan` can end in a panic of the wallet library on a block that is not well formed. The same step has to
  check each block first.
- Nothing here compares two servers.
- `detected_since` returns every transaction above the cursor in one list.
- The scan is tested with blocks made in the tests; the client is tested against local servers only. Test
  transactions are built in the tests and are not valid on any network.
