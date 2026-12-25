# facilitator

The service that issues invoices, checks their payments and says once that a request may be served. The rules are in
[`spec/v1.md`](../../spec/v1.md), and what each crate does is in [`crates/README.md`](../README.md).

## After a restore

After any restore of the database file `invoices.sqlite`, whatever the age of the backup, run this before the service
starts again:

```
facilitator restored --data-dir <PATH>
```

It is mandatory. Nothing else detects a restore: the service starts on a restored file as on any other. The file does
not hold what was served after the backup, so without the command such an invoice can be served a second time.

The command refuses every invoice that the file holds as not served, and this cannot be taken back. A merchant that
asks for such an invoice gets the answer for a nonce that nobody has. The command prints the row number and the state
of each invoice that it refused, and how many they are. Some of them may be paid: look at those, since their payers
are not served by the service any more. Do not run it on a database that was not restored: it cannot tell, and it
refuses the invoices that payers are about to use.

A refused invoice still counts as an open invoice of its merchant until its state ends by itself, and a paid one that
was refused reads as `none`, so the operator settles it with the merchant from the list that the command printed.

Restore in this order, as the user of the service:

1. Stop the service.
2. Move `invoices.sqlite` and the files `invoices.sqlite-wal`, `invoices.sqlite-shm` and `invoices.sqlite-journal`,
   those that are there, out of the data directory. A log that stays behind belongs to another file.
3. Copy the backup in, with its `-wal` file when it has one.
4. Run the command. It refuses to run while the service holds the directory, when the directory or the
   database is open to other users, and when there is no database in the directory.
5. Start the service.

What a restore also loses, and the command cannot bring back:

- The invoices that were issued after the backup. Their payments are then reported as payments that name no invoice.
- The ids of the calls accepted after the backup, and the latest time at which a call was accepted. A call that was
  recorded can be accepted once more while its time is within 60 seconds of the clock.

## Backup

No command makes a backup yet. Stop the service and copy `invoices.sqlite`, together with `invoices.sqlite-wal` when
that file is there. A copy made while the service runs can be torn.
