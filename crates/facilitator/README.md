# facilitator

The service that issues invoices, checks their payments and says once that a request may be served. The rules are in
[`spec/v1.md`](../../spec/v1.md), and what each crate does is in [`crates/README.md`](../README.md).

## The keys of the wallet

The service only sees payments. It never holds the seed, which can spend them. The operator makes the seed and the
viewing keys on another machine with `bootstrap`, a tool that no image of the service may hold.

On the operator's machine, with a private folder `<KEYS>` for the seed and another one, `<OUT>`, for what leaves:

```
bootstrap seed --seed-file <KEYS>/seed
bootstrap keys --seed-file <KEYS>/seed --birthday <HEIGHT> --out-dir <OUT>/viewing-keys
```

1. `<HEIGHT>` is a testnet block height at least 100 blocks below the tip, and below the first payment. A payment
   under it is never seen.
2. The second command prints two check addresses. Write them down with `<HEIGHT>`, apart from the folder.
3. Copy the seed file to a backup that is not on this machine, and write the first birthday next to it. Run
   `bootstrap keys` on the copy, with another `--out-dir`: the same two addresses prove the copy.
   Delete that second folder at once. Whenever a wallet is made again from this seed, use the first birthday: one that
   is too low only costs time.
4. Take the folder `viewing-keys`, and nothing else, to the machine of the service. Who has it can see every payment
   to every shop, so take it over an encrypted channel, and keep any copy of it encrypted. A drive without Unix file
   modes does not keep the modes that the import asks for: set them again after the copy.
5. Only when the project's own payments are to be shown to others: add
   `--evidence-incoming-viewing-key <OUT>/evidence-incoming-viewing-key` to the second command. It writes the incoming
   viewing key of the evidence account, the only key that is ever to be published, to a file of its own. Put it
   neither next to the seed nor in the folder `viewing-keys`, and do not take it to the machine of the service. It
   opens every payment to that account, from the first one on, so keep it private until the key is published on
   purpose. If the command was stopped in the middle, delete the file and the folder that this run made, and only
   those, and run it again. If it refused because one of them was already there, delete nothing: that one is older, so
   give another path. To make the file later, run the command again on the seed with another `--out-dir`, compare the
   two addresses, and delete that second folder at once.

On the machine of the service, as its user, with the service stopped:

```
facilitator import-accounts --data-dir <PATH> --keys-from <PATH>/viewing-keys \
  --lightwalletd-url-file <FILE> --hosted-check <ADDRESS> --evidence-check <ADDRESS> \
  --birthday-check <HEIGHT>
```

The folder must have mode 0700, and its three files and the file with the URL mode 0600. Take the two addresses
and the height from your note, not from anything that came with the folder: the command writes nothing when one of them
differs.

When it says that both accounts are in the wallet, delete the folder from this machine and from the operator's: the seed
makes it again. When it stopped before that, run it again before the service starts: an account that is already there is
left as it is. The key of an account and its birthday cannot be changed later. When the command says that an account has
another key or birthday and the service never ran on this wallet, move the files whose names start with `wallet.sqlite`
out of the data directory and run it again.

The command refuses a birthday above the height of the oldest invoice, and keys that do not give the address of every
shop in the database. When the database has already followed a wallet, it also refuses a wallet that is new or lacks an
account: restore `wallet.sqlite` from its [backup](#backup) then. Without a backup of it the wallet has to be
[scanned again](../zcash-watch/README.md#scanning-again), and no command does that yet. Do not move `invoices.sqlite`
away to get past the refusal: the service would then miss payments without a word.

For the watcher, see [restart](../zcash-watch/README.md#restart),
[choosing the birthday](../zcash-watch/README.md#the-birthday-of-an-account) and
[scanning again](../zcash-watch/README.md#scanning-again).

## Registering a shop

The two accounts must be in the wallet. Make the directory of the API keys once, with mode 0700 and outside the data
directory. Then, as the user of the service and with the service stopped:

```
facilitator merchant register --data-dir <PATH> --merchant-keys-dir <PATH> --key-id <NAME> --payee <ADDRESS> \
  --open-cap <NUMBER> --daily-count-cap <NUMBER> --daily-value-cap-zat <ZATOSHIS>
```

`--key-id` is the public name of the shop. `--payee` is the BSC address the shop is paid at, as its wallet shows it: an
address with a capital or small letter changed is refused. `facilitator merchant register --help` explains the limits.

The command gives the shop a new Zcash address and a new API key. It prints the key id, the Zcash address, its account,
the path of the key file and the payout address, and never the key. It warns when another shop has the same payout
address.

With `--evidence` the shop gets an address of the evidence account. The incoming viewing key of that account is meant
to be published, so that anybody can check a payment. Whoever has it reads the address, the amount and the memo of
every payment to that account, and the time of its block, those of before too. The memo has the nonce of the invoice.
When the invoice was paid out, the nonce leads to the payout and to the payout address. So:

- Use it only for a shop of your own that your own scripts pay, never for a shop of somebody else. Give the shop's API
  key to nobody else, and let nobody else reach its `merchant serve`, which gets an invoice for whoever asks it. Once
  the key is published, a stranger's payment can be read by everybody too.
- Give the shop a payout address that no other shop has.
- Look at the line `account:` before the first payment. A shop never changes its account. When the option was forgotten
  or was wrong, register the shop again under another key id. Give the key of the first one to nobody, and leave its
  file where it is: the service does not start without it. The warning about the same payout address is expected then.

Before the key is published:

- Wait until the last payment you want to show was served. With the key, somebody else can read the memo of a payment
  that was not served yet. If they can also reach the shop and guess the request, they can take the answer that was
  paid for. This ends when the invoice was served, or with its lifetime of 152 blocks, about an hour after it was
  issued. Take no payment there after the key is published: the same would hold for it.
- Look, with the service stopped, that every shop of the account is your own:
  `sqlite3 -readonly <PATH>/invoices.sqlite "SELECT key_id, address, payee FROM merchant WHERE account = 1"`
  A shop that a restore lost is not in the file, so look at your record of the shops too.
- The file `evidence.ufvk` is not the key to publish: it also shows what the account sends. The key to publish is the one
  that `bootstrap keys --evidence-incoming-viewing-key` writes, and it begins with `uivktest1`.
- Do not publish the key before it has opened a recorded payment: `verify-evidence` does that, see
  [`evidence/README.md`](../../evidence/README.md#verify-evidence). Compare the SHA-256 of the file that opened the
  payment with that of the file you publish.

After the registration, for every shop:

1. Write down the key id, the Zcash address, its account, the payout address and the limits, apart from this machine,
   from the first shop on. After a restore, only this record brings the address of a shop back.
2. The owner of the payout contract registers the payout address there, with the owner key and never on this machine:
   [`contracts/README.md`](../../contracts/README.md#deploy-and-register). They take the address from the shop itself.
   The one that the command prints is only to compare. When the two differ, the owner does not register it. Then, and
   also when the contract refuses the address, the shop does not get the key: find out why, then register the shop again
   under another key id, with the right address. The first registration stays in the database and cannot be changed, so
   leave its key file where it is.
3. Take the key file to the shop over an encrypted channel, straight into the standard input of `merchant init`. Whoever
   has the key can make invoices as the shop. The service keeps its own copy of the file.
4. Start the service. It reads the keys at its start.

To give a shop another key, also when the old one may be known to others, stop the service, run this, take the new file
to the shop and start the service:

```
facilitator merchant new-key --data-dir <PATH> --merchant-keys-dir <PATH> --key-id <NAME>
```

Check that `--merchant-keys-dir` is the directory the service reads: in another one the old key stays valid, and the
command warns only when it finds no file there. The old key is refused from that start on, unless a rollback brings its
file back: see step 6 of [the steps](#steps) after a restore. The address of the shop stays.

## Running the service

`facilitator serve` runs three parts in one process. The watcher follows the wallet and the invoices. The payout worker
pays the merchants. The API answers them. It is for testnets only, and it listens on a loopback address only.

```
facilitator serve --data-dir <PATH> --merchant-keys-dir <PATH> --settler-key-file <PATH> \
  --bsc-rpc-url-file <PATH> --lightwalletd-url-file <PATH> --second-lightwalletd-url-file <PATH>
```

1. Import the viewing keys and register the shops first. Every file of a secret has mode 0600, and each directory 0700.
   The settler key is not the key of the owner of the payout contract.
2. The second lightwalletd server has to be of another operator than the first one. The service refuses the same address
   twice; it cannot see that two addresses are of one operator.
3. After a restore of the database run `facilitator restored` [before the service starts](#after-a-restore).
4. Never run a copy of the data directory with the same settler key, on this machine or on another one. The lock is on
   the directory, so nothing refuses the second service, and the two would sign with the same account.
5. Give the service 300 seconds to stop, `TimeoutStopSec=300` with systemd. Once both handlers are installed, the first
   `SIGTERM` or `SIGINT` requests a stop. A stop while the service still starts ends it, unless the start fails first.
   Later it waits for the turn of the watcher, the step of the worker and the calls that are under way. It can need
   longer: with servers that answer slowly, when a client does not take its answer, or when nobody reads its standard
   error any more. When it is killed then, or ended by another signal, no payout that was signed is lost: each is stored
   before it is sent, and the next start goes on with it. An invoice under review can miss its last reading then: see
   the [limits of the watcher](../README.md).
6. A new version can change the files of the data directory at its first start, also when that start is refused. Copy
   the directory before, with the service stopped, and see step 4 for the copy.
7. Keep something reading the standard error of the service. When it is a pipe that is full, a thread writing to it
   blocks.

The API is at `127.0.0.1:8403` unless `--listen` names another port or loopback address. It starts listening after it
observes a good turn, and connections before that are refused. A turn is good when the wallet reached the tip observed
by the scan and has a scanned block, and the step after it ended without an error. After a long stop, or with a new
wallet, that takes until the scan is done and such a step has ended. Then the command prints the address. The service
does not start when another program listens there, and no other one can listen there while it waits. If the service
cannot listen after the good turn, it ends with an error: find out which program has the address before a new start.

### What the log says

The log goes to standard error, one line for each event. It holds no key, no address of a server, no nonce and no
transaction id. It names invoices and merchants by the numbers of their rows, and has amounts in zatoshis. A bad turn
logs an additional error once at least five minutes have passed since the latest of startup, the last good turn and
the last such error.

- **A turn was not good.** The line has the cause. Mostly a source did not answer, and the next turn tries again after
  20 seconds. No payout is begun until a turn is good. The API stays open, and issues no invoice once the last tip is
  more than 50 seconds old.
- **A turn ended at an invoice, a block, the list and the heights, or the refused invoices, with an error of the
  database.** When the same line comes back in every turn, the same part of the step keeps failing. Then all payouts
  wait, and after a new start the API stays closed, until a person acts. Look at the disk first: whether it is full,
  or read-only. If it is not, stop the service, keep a copy of the data directory as it is, and ask for help with the
  text of that line. Do not change the database by hand.
- **A part of the service ended.** The service then stops by itself, with an exit code that is not 0. When the watcher
  keeps detecting a corrupt row, it stops again after every new start, so do not let a supervisor start it again for
  ever.
- **A task panicked.** The line has the place in the code. After a panic in one scan or in one call the service goes on.
  When a part of it panicked, the item above holds.
- **A payout waits for more than an hour.** Do not pay it by hand: a transaction may be out. The line gives the reason.
  The hour is counted from the first wait this process saw or the most recent wait error, so it begins again with each
  start.
- **An invoice that was refused after a restore has a payment.** What to do depends on its state: see
  [the refused invoices](#the-refused-invoices).

### Limits

- One write that always fails holds the payouts of every merchant, and not only of the one it belongs to.
- The API does not close again when later turns are not good. It issues an invoice, or says that a request may be
  served, only while the last tip that was read is recent.
- A signed payout that has no recorded hand-in yet needs a good last turn, and a tip that is at most 50 seconds old,
  counted from before the question for it. The worker starts another round 10 seconds after the previous round ends. It
  can miss a tip even with a fast BSC node, including when the tip ages during the watcher turn or between visits to an
  invoice. Then the payout waits for another tip, and nothing limits how often that happens.
- Another wallet file that has scanned a block, with both accounts, birthdays that reach the oldest invoice and the keys
  of the registered shops is taken for the one that the database followed.
- One transaction that can never be applied can keep unpaid invoices open for any merchant: see the [limits of the
  watcher](../README.md).

## What became of an invoice

With the service stopped, this reads the nonce of one invoice from standard input and never prints it:

```
facilitator invoice --data-dir <PATH>
```

It prints this, with the time in Unix milliseconds and the invoice and its merchant by the numbers of their rows:

```
invoice 2 of merchant 3
issued at: 1800000000000
state: SETTLED
served: yes
refused after a restore: no
payout to the merchant: paid
transaction 0x<HASH>: the contract held a payout of the invoice after it
```

When the payout worker recorded why the payout waits, `last recorded payout wait: <REASON>` comes next. The invoice
may have moved on since. There is one last line for each transaction that the service signed for the payout and
stored, with what became of it. One that was signed just before the service stopped may not be stored: it was not
sent. A stored one can have been reverted or never sent. A transaction that somebody else sent is not there, so there
can be no line for an invoice that is paid. A block explorer shows what a transaction did, and nothing for one that
was never sent. The hash leads to the invoice, so give it only to the payer and the merchant of that invoice.

It does not show whether more than the amount was paid. That can be reported as a row of the table `reported` with the
reason `possible_surplus`. The row is a hint: after a reorganisation of the Zcash chain it can be too much, or missing.
Check the wallet before anything is paid back.

## After a restore

After any restore of the database file `invoices.sqlite`, whatever the age of the backup, run this before the service
starts again:

```
facilitator restored --data-dir <PATH>
```

It is mandatory. Nothing else detects a restore: the service starts on a restored file as on any other. The file does
not hold what was served after the backup, so without the command such an invoice can be served a second time.

A volume, a virtual machine or a disk snapshot that is rolled back is a restore too. Switch off any automatic start of
the service before you roll one back: otherwise the service can start on the old file before you run the command.

Run the command again after every new restore, also when an earlier one was already dealt with.

The command refuses every invoice that the file holds as not served, and this cannot be taken back. A merchant that
asks for such an invoice gets the answer for a nonce that nobody has. Do not run it on a database that was not
restored: it cannot tell, and it refuses the invoices that payers are about to use.

It changes the directory it is given, with no preview. Check the path before you run it, and check the first line,
the number of invoices in the file, against what you expect. It prints this:

```
invoices in the database: 3
invoice 1 of merchant 1 (shop-1), issued at 1800000000000, refused at 1800003600000, lifetime to block 4200152: CREATED, 0 of 1000000 zat found
invoice 3 of merchant 3 (shop-3), issued at 1800000060000, refused at 1800003600000, lifetime to block 4200154: UNDERPAID, 700000 of 1000000 zat found
invoices refused by this run: 2
invoices refused in all: 2
```

The numbers of an invoice and of a merchant are those of their rows, and the key id of the merchant is beside its
number. The times are in Unix milliseconds. The list holds every refused invoice, also those of an earlier run: those
of one run have the same time after `refused at`. What was found is what the payments pay that are on the chain or can
come there, as the service read them last.

Once the service has started after the command, do not run it again until the next restore: it would refuse the
invoices issued since that were not served. To see the list again, use the command
[of the next section](#the-refused-invoices), which refuses none.

If the service started on a restored file before the command ran, stop it and run the command now. It also refuses the
invoices issued since that start that were not served. That is the lesser loss: without it, an invoice that was
already served can be served again.

### The refused invoices

The states that `restored` prints are those of the restored file. Any invoice in the list may have been paid since the
backup, and any of them may already have been served before the loss, whatever its state. So look at all of them again
after the watcher has caught up with the chain, and once more when the lifetimes of these invoices have ended. Stop
the service for this, and run as its user:

```
facilitator refused-invoices --data-dir <PATH>
```

It prints the lines of the list above as they are now, with the number of refused invoices. It refuses no invoice and
changes none, however often it runs, so the invoices issued since the restore stay as they are.

The running service tells it too. When it finds that a refused invoice has a payment, its log gets one line with the
rows of the invoice and of its merchant, the state, and how much of the amount was found by then. The table `reported`
gets one row with the reason `refused_invoice`, for the first of those payments. This happens once for each invoice.
The list shows what the service read last, so also what came later. For an invoice that the service no longer watches,
such as one that is `EXPIRED`, a later change on the chain may not show. After a restore there can be many such lines
at once, for the payments that were in the backup too. The line of the log is lost when the service is killed at that
moment, and the row is not, so look at the list also when the log says nothing.

Neither the log nor the list knows whether a payer was served between the backup and the loss.

Some payments that name a refused invoice do not count for it, and the list does not show them: for example one to the
address of another merchant, or one that came after many others for the same invoice. When the service can read them,
those are in the table `reported` with another reason, and mostly with the number of the invoice.

Before anybody serves by hand, compare with the merchant's own records, and with the file that was moved away, if it
can still be read. This query shows what that file knows. It needs the program `sqlite3`, and a file of schema
version 4 or later: an older one does not hold what was served. `PRAGMA user_version;` shows the version.

```
sqlite3 -readonly -header <OLD PATH>/invoices.sqlite "SELECT invoice.id, merchant_id, key_id, amount_zat,
  issued_at_ms, lifetime, state, served_at_ms
  FROM invoice JOIN merchant ON merchant.id = merchant_id ORDER BY issued_at_ms, invoice.id"
```

An invoice with a `served_at_ms` was served. Match the invoices by merchant, amount and `issued_at_ms`, which is the
time after `issued at` in the list, not by row number: row numbers are used again after a restore, so a number in the
old file or in an older log may name another invoice. If more than one invoice matches, the merchant's own records
decide.

The state of a refused invoice still moves with its payments, and it is paid out by its state, like any other.
`facilitator serve` starts the payouts, after a good turn. Never pay the merchant by hand: a payout can still follow,
and a second one by hand cannot be taken back. Do not refund the payer either: nothing here says who paid. What else
there is to do depends on the state:

| State | What follows |
|---|---|
| `CREATED`, `UNDERPAID`, `SEEN` | Nothing yet. Look again when the lifetime has ended, and later while it stays so. |
| `CONFIRMED`, `SETTLING`, `FAILED_PAYOUT` | A payout to the merchant can follow. Once the state is `SETTLED`, the merchant settles with a payer who was not served. |
| `SETTLED` | The merchant was paid. The merchant settles with a payer who was not served. |
| `PAYOUT_MISMATCH` | The contract holds another payout for this invoice. A person has to look at it. |
| `UNDER_REVIEW` | Nothing is paid out while it stays so. It can still be confirmed later: the service looks at its payments again until it has read 3 blocks past the lifetime, and a payment in time that the wallet finds after that counts too. |
| `EXPIRED` | The service starts no payout, also when a payment came later. |

Where the state shows no payout, one can still have been made between the backup and the loss: the restored file does
not hold it. Check the merchant's records, and the contract if in doubt, before you tell the merchant whether they
were paid or ask them to settle with the payer. No command moves the ZEC of a payment that is not paid out.

A payer or a merchant who asks has the nonce of the invoice: see [what became of an invoice](#what-became-of-an-invoice).

A refused invoice reads as `none` for its merchant, also when it is paid. It still counts as an open invoice of its
merchant until its state ends by itself.

### Steps

Restore in this order, as the user of the service:

1. Stop the service.
2. Move `invoices.sqlite` and the files `invoices.sqlite-wal`, `invoices.sqlite-shm` and `invoices.sqlite-journal`,
   those that are there, out of the data directory. A log that stays behind belongs to another file.
3. Copy the backup in, with its `-wal` file when it has one. Leave `wallet.sqlite` as it is. When it was lost too,
   copy in the one from the same backup, also with its `-wal` file.
4. Run the command. It refuses to run while the service holds the directory, and when there is no database in the
   directory. The directory must have mode 0700, and the database must not be writable by other users.
5. Register the merchants again that the restore lost, from your record: `facilitator merchant register` as for a new
   shop, with `--address` and the Zcash address the shop had, and with `--evidence` when it was of the evidence
   account. Take that address from your record and never from the shop: the command cannot tell whose address it was,
   and it cannot be changed later. Compare the key id, the Zcash address and the payout address that it prints, and
   the limits you gave, with the record. The command gives each a new key, which replaces the file that is still there
   in `--merchant-keys-dir`: take it to the shop. Without `--address` the shop would get another address, and payments
   to the old one would not be found.
6. Change the key of every other merchant with `facilitator merchant new-key`, and take each file to its merchant, in
   two cases: when the directory of the API keys was rolled back or restored too, because a key that was replaced since
   is then accepted again; and when the clock had run ahead before the restore, as the clock recovery in
   [`crates/README.md`](../README.md) says.
   The command `clock-reset` cannot check the second case here: the restored file does not know the keys that were
   used after the backup.
7. Start the service.

### What a restore also loses

The command cannot bring this back:

- The invoices that were issued after the backup. When their merchant is still in the file, their payments are reported
  as payments that name no invoice.
- The merchants that were registered after the backup. The service reads only the wallet accounts of the merchants in
  the file. So a payment to a lost merchant is not reported, unless a merchant in the file has the same account.
  Register the lost merchants before the service starts: a transaction that it has handled by then may not be read
  again.
- What was changed for a merchant since the backup, such as its key id, its payee or its limits. It goes back to the
  older value. Check the merchants before you start the service.
- The API keys that were replaced since the backup, when the directory of the API keys went back too, as with a volume or
  a virtual machine that is rolled back. The service then accepts the old key and refuses the new one: step 6.
- The ids of the calls accepted after the backup, and the latest time at which a call was accepted. A call that was
  recorded can be accepted once more while its time is within 60 seconds of the clock.
- Which keys were used after the backup, and that the clock was reset since. The service may then start with a key that
  a clock reset had replaced. Check that every key file holds the present key of its merchant.

A new merchant can get the row number of a lost one, so a merchant number in an older log may name another merchant.

## Backup

No command makes a backup yet. Stop the service and copy `invoices.sqlite`, together with `invoices.sqlite-wal` when
that file is there. A copy made while the service runs can be torn.

Copy `wallet.sqlite`, with `wallet.sqlite-wal` when that file is there, in the same stop, and keep the two copies
together. It holds the viewing keys, so encrypt the copy and keep it as private as the keys.

The directory of the API keys is not part of the backup. When it is lost, give every shop a new key with
`facilitator merchant new-key`: an old copy can hold a key that was replaced.
