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

The command gives the shop a new Zcash address and a new API key. It prints the key id, the Zcash address, the path of
the key file and the payout address, and never the key. It warns when another shop has the same payout address.

1. Write down the key id, the Zcash address, the payout address and the limits, apart from this machine, from the first
   shop on. After a restore, only this record brings the address of a shop back.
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
invoice 1 of merchant 1, issued at 1800000000000: CREATED
invoice 3 of merchant 3, issued at 1800000060000: UNDERPAID
invoices refused by this run: 2
invoices refused in all: 2
```

The numbers of an invoice and of a merchant are those of their rows, and the times are in Unix milliseconds. The list holds every refused invoice, also those
of an earlier run. When the list was lost or could not be printed, run the command again before the service starts: it
prints the whole list. Once the service has started after the command, do not run it again until the next restore: it
would refuse the invoices issued since.

If the service started on a restored file before the command ran, stop it and run the command now. It also refuses the
invoices issued since that start. That is the lesser loss: without it, an invoice that was already served can be served
again.

### The refused invoices

The states in the list are those of the restored file. Any invoice in the list may have been paid since the backup,
and any of them may already have been served before the loss, whatever its state. So look at all of them again after
the watcher has caught up with the chain, and once more when the lifetimes of these invoices have ended. Stop the
service for this, and run the query as the user of the service. It changes no row:

```
sqlite3 -readonly -header <PATH>/invoices.sqlite "SELECT invoice.id, merchant_id, key_id, amount_zat,
  datetime(issued_at_ms / 1000, 'unixepoch') AS issued_utc, lifetime, state, refused_at_ms
  FROM invoice JOIN merchant ON merchant.id = merchant_id
  WHERE refused_at_ms IS NOT NULL ORDER BY invoice.id"
```

`key_id` names the merchant. `amount_zat` is in zatoshis, `lifetime` is a block height, and `refused_at_ms` is in Unix
milliseconds: it tells the invoices of one run of the command from those of another.

Before you serve or refund anything by hand, compare with the merchant's own records, and with the file that was moved
away, if it can still be read. This query shows what that file knows. It also works on a file of an older version, which
has no `refused_at_ms`:

```
sqlite3 -readonly -header <OLD PATH>/invoices.sqlite "SELECT invoice.id, merchant_id, key_id, amount_zat,
  datetime(issued_at_ms / 1000, 'unixepoch') AS issued_utc, lifetime, state, served_at_ms
  FROM invoice JOIN merchant ON merchant.id = merchant_id ORDER BY issued_at_ms, invoice.id"
```

An invoice with a `served_at_ms` was served. Match the invoices by merchant, time and amount, not by row number: row
numbers are used again after a restore, so a number in the old file or in an older log may name another invoice.

The state of a refused invoice still moves with its payments, and one that was paid is paid out by its state, like any
other: from `CONFIRMED`, and not from every state. One that stays in `UNDER_REVIEW`, for example, is not paid out. No
command starts the payouts in this version, so they follow later. The rule for every refused invoice:

- Do not pay the merchant by hand. A payout can still follow, and a second one by hand cannot be taken back.
- Do not refund the payer. The payout is for the merchant, so the merchant settles with a payer who was not served.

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
   shop, with `--address` and the Zcash address the shop had. Take that address from your record and never from the
   shop: the command cannot tell whose address it was, and it cannot be changed later. Compare the key id, the Zcash
   address and the payout address that it prints, and the limits you gave, with the record. The command gives each a new
   key, which replaces the file that is still there in `--merchant-keys-dir`: take it to the shop. Without
   `--address` the shop would get another address, and payments to the old one would not be found.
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
