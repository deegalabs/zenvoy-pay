# zcash-watch

Reads Zcash testnet payments with viewing keys only. No seed and no key that spends is read, held or derived
here. It is a library: the watcher of `facilitator` calls it, and no command runs that yet.

## The parts

| Part | What it does |
|---|---|
| `Wallet` | the wallet database `wallet.sqlite` in the data directory, kept by `zcash_client_sqlite`. It says how far it has scanned and which transactions pay one of its accounts: an id and a height, nothing else |
| `Lightwalletd` | the one client of a lightwalletd server, over TLS: the tip, one transaction, the mempool, the state an account starts from, and the blocks, states and block hashes of a sync |
| `sync_step` | brings a wallet nearer to the tip: asks for at most 99 blocks, checks them, scans them, and takes the wallet back when its last blocks were replaced |
| `check` | the only way to blocks that `Wallet::scan` takes |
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

The wallet keeps what it scanned. After a restart, `Wallet::open` opens the same file and `sync_step` goes on
from the height stored there. The blocks of a step are stored together or not at all, and so is a rewind, so a
stop at any point leaves a height to go on from: a stop between the search for the common block and the rewind
changes nothing, and the next step searches again. `sync_step` takes the wallet and hands it back. When its
thread ends in a panic, or the caller drops the step before its end, there is no wallet to hand back: open it
again. A dropped step may still be writing in its thread, so a caller that may stop waiting runs the step in a task
of its own and awaits the handle of that task before it opens the wallet. The caller keeps its own cursor for
`detected_since`.

`detected_since` lists what is true now. A reorganisation of the chain can place a transaction at a height that
was scanned before, move one that was listed to another height, or take a listed one out of the chain. A caller
that must miss nothing asks from a cursor below every height a reorganisation can still change, keeps for each
transaction id the height it last handled, and reads the transaction again whenever the listed height differs
from it.

Importing an account can empty this list and lower `fully_scanned` until the blocks are scanned again; the
caller then starts from a cursor below the new birthday.

## Sync

One step asks for the tip, for the state of the chain at the last block the wallet scanned, and for the blocks
after it. Before the wallet sees them:

- the state has to be of the test network and of that height, with the block hash and the three note trees the
  wallet holds there. Before the first scan the wallet holds neither, and the state has to have the note tree
  sizes the account with the lowest birthday was imported with;
- each block has the next height, names the hash of the block before it, and states note tree sizes that are the
  sizes before it plus its own outputs;
- each hash, id, nullifier, commitment, key and ciphertext has the length of its type, and no header is there;
- no block has a transaction the wallet lists at another height;
- there are at most 99 blocks and 32 MiB of them, each at most 1 MiB and 27,000 transactions. A block the server did
  not send yet is not an error: what came is scanned.

At the tip there is no block to ask for, and the state there is compared all the same. `at_tip` is set only after
that.

The hashes are statements of the server. The checks show that its answers are consistent with each other and with
the wallet. They do not show which chain is the main one: proof of work is not checked.

Before the first scan the wallet has no hash of the block before the birthday. The first state is compared with the
birthday by the sizes of the note trees only. Its hash, and what the trees hold, are the word of the server, as the
birthday was. The first block has to follow that state, by its previous hash and by the tree sizes.

When the last block of the wallet has another hash at the server, the step asks for the hashes of the blocks below
it, from the top down and at most 99, takes the wallet back to the highest one both have, and goes on from there. It
does so once in a step, and for no other error. An answer without every hash that was asked is an error of that
answer and changes nothing. A server whose tip is below the wallet is reported and changes nothing.

These errors stop a wallet. It is left as it is, or at the block that `SyncError::rewound_to` names when the step had
taken it back already:

- `DeepReorg`: none of the 99 blocks below the last one is common, or none of those the wallet holds when they are
  fewer. A reorganisation that reaches the first block the wallet scanned ends here however short it is;
- `Rewind`: the library cannot go back to the common block any more;
- `NoteTree`: the note trees at the last block are others than the wallet holds, under the same hash;
- `FirstState`: the first state has other note tree sizes than the birthday;
- `Repeated`: a block has a transaction the wallet lists at another height;
- `Conflict`: the wallet database refused the scan, because the blocks do not agree with what it keeps already, for
  example a note it holds that comes under another transaction id. It keeps the notes of blocks that were taken back
  too;
- `HashDifference`, `Rewind`, `Repeated` or `Conflict`, when an account was imported below blocks that were replaced
  since.

When one of them comes again with an answer that is known to be good, the way out is the same for all: a new wallet
file, with the accounts imported again, as in "Scanning again".

One more thing stops a wallet, and a new wallet file does not help: a block whose message is above 1 MiB. Its height
stays `Unavailable` from that server whatever the size of the step, and the wallet stays below it. The limit has
room for a full block from a server that leaves out the transactions without a shielded part, which the client
expects when it names no pool. The way out is a server that does.

When the answer with the blocks is over a limit or late, `SyncError::wants_fewer` says so and `next_size` gives the
size for the next step: half, down to one block, and twice as many again after a scan. The search for the common
block does not use that size: it makes its own questions smaller, down to one hash. One step asks at most 107
questions. The client bounds the time of each; a limit for the whole step is the caller's.

## The birthday of an account

An account is imported once, with the height it is scanned from. Payments mined below that height are never
found. Choose the height of a block before the first address of the account was given to anyone: a lower
height only costs scan time, a higher one loses payments. `Lightwalletd::birthday` asks the server for the
state of the chain at the end of the block before that height, and takes only a state of the test network at
that block whose trees can be read. What the state holds is the word of that server: a state with empty trees
is taken here, and the first state and the first block of the sync then have to agree with its sizes. An account that
is in the wallet cannot be imported again, and neither can its key under another number.

`Wallet::import` compares that state with what the wallet has, and refuses a difference with the wallet as it was:
another hash (`HashDifference`) or other note trees (`NoteTree`) than the block the wallet holds before the
birthday, and other note tree sizes than another account of the same birthday was imported with (`FirstState`).

## Scanning again

There is no call that scans a wallet again. To scan from the start, stop the process, move `wallet.sqlite` and
the file a stopped write can leave beside it (`wallet.sqlite-journal`) out of the data directory together, then
open the wallet, import each account with its birthday and scan. Keep the old files until the new wallet has
reached the tip.

## Limits

- Nothing here compares two servers, and nothing repeats `sync_step`: the caller does.
- A wallet cannot go back further than 99 blocks. The library keeps what a rewind needs for about 100 blocks, so
  after a rewind the wallet can go back less far until as many blocks are scanned again. When the chain was replaced
  below that point, a new wallet file is needed.
- The byte limits count encoded bytes. The decoded blocks take a multiple of that in memory, which was not measured
  on real blocks.
- `detected_since` returns every transaction above the cursor in one list.
- The scan is tested with blocks made in the tests; the client is tested against local servers only. Test
  transactions are built in the tests and are not valid on any network.
