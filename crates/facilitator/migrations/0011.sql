-- The payouts: which invoice was queued, which transactions were signed for it, and why one waits.
-- What is here is never deleted. A transaction id and a record lead to the invoice key (rule F8 of
-- spec/v1.md): they are stored, and no log and no error holds them.

-- Written in the transaction that moves the invoice to SETTLING.
CREATE TABLE payout (
    invoice_id INTEGER PRIMARY KEY REFERENCES invoice (id),
    queued_at_ms INTEGER NOT NULL CHECK (queued_at_ms >= 0),
    -- When both Zcash sources last showed the payments that the payout rests on.
    agreed_at_ms INTEGER NOT NULL CHECK (agreed_at_ms >= 0),
    -- How many times the payout was refused or lost its transaction. The wait grows with it.
    setbacks INTEGER NOT NULL DEFAULT 0 CHECK (setbacks >= 0),
    -- Nothing new is signed before this time.
    next_try_ms INTEGER NOT NULL DEFAULT 0 CHECK (next_try_ms >= 0)
) STRICT;

CREATE TRIGGER payout_is_kept
BEFORE DELETE ON payout
BEGIN
    SELECT RAISE(ABORT, 'a payout is never deleted');
END;

-- One signed transaction of a payout.
CREATE TABLE payout_attempt (
    -- A later one has a higher number, because no row is ever deleted.
    id INTEGER PRIMARY KEY,
    invoice_id INTEGER NOT NULL REFERENCES payout (invoice_id),
    txid BLOB NOT NULL UNIQUE CHECK (length(txid) = 32),
    -- What the settlement adapter needs to send the same bytes again. Nobody else reads it.
    record BLOB NOT NULL,
    signed_at_ms INTEGER NOT NULL CHECK (signed_at_ms >= 0),
    -- Written before the first call that hands the attempt to the adapter. Without it the transaction
    -- was never sent. With it the transaction may be included at any time, whatever happened after.
    handed_in_at_ms INTEGER CHECK (handed_in_at_ms >= 0),
    -- What the adapter last said became of it, or null while it may be included.
    outcome TEXT CHECK (outcome IN ('reverted', 'cannot_land', 'paid')),
    CHECK (outcome IS NULL OR outcome = 'paid' OR handed_in_at_ms IS NOT NULL)
) STRICT;

CREATE INDEX payout_attempt_by_invoice ON payout_attempt (invoice_id, id);

CREATE TRIGGER payout_attempt_is_fixed
BEFORE UPDATE ON payout_attempt
WHEN NEW.id IS NOT OLD.id
    OR NEW.invoice_id IS NOT OLD.invoice_id
    OR NEW.txid IS NOT OLD.txid
    OR NEW.record IS NOT OLD.record
    OR NEW.signed_at_ms IS NOT OLD.signed_at_ms
    OR (OLD.handed_in_at_ms IS NOT NULL AND NEW.handed_in_at_ms IS NOT OLD.handed_in_at_ms)
BEGIN
    SELECT RAISE(ABORT, 'a signed transaction never changes');
END;

CREATE TRIGGER payout_attempt_is_kept
BEFORE DELETE ON payout_attempt
BEGIN
    SELECT RAISE(ABORT, 'a signed transaction is never deleted');
END;

-- Why an invoice that is to be paid is not paid yet: one reason for each, the present one. The row goes
-- when the payout ends or the invoice is not to be paid any more.
CREATE TABLE payout_wait (
    invoice_id INTEGER PRIMARY KEY REFERENCES invoice (id),
    reason TEXT NOT NULL,
    -- The settlement adapter's own words, when it gave a reason.
    detail TEXT,
    since_ms INTEGER NOT NULL CHECK (since_ms >= 0)
) STRICT;
