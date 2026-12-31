-- Version 2: the payments of an invoice, what was read of the chain, and the moves of the state.

-- What one transaction pays to one invoice: the sum of its outputs that pay it, never nothing.
CREATE TABLE payment (
    id INTEGER PRIMARY KEY,
    invoice_id INTEGER NOT NULL REFERENCES invoice (id),
    txid BLOB NOT NULL CHECK (length(txid) = 32),
    value_zat INTEGER NOT NULL CHECK (value_zat > 0),
    -- Where the last reading placed the transaction.
    place TEXT NOT NULL CHECK (place IN ('mined', 'mempool', 'not_on_chain', 'gone')),
    mined_height INTEGER CHECK (mined_height >= 0),
    -- Whether any reading found it in a block of the main chain.
    seen_mined INTEGER NOT NULL CHECK (seen_mined IN (0, 1)),
    -- scan.decided_height when the payment was first read.
    first_seen_decided INTEGER CHECK (first_seen_decided >= 0),
    -- The number of the last reading (scan.last_reading). An earlier one does not replace it.
    reading INTEGER NOT NULL CHECK (reading > 0),
    -- In how many steps the payment was to be read and was not, since the last reading.
    missed INTEGER NOT NULL DEFAULT 0 CHECK (missed >= 0),
    -- On insertion, stores the last number given out. A watcher turn sets the same new number on every
    -- payment of the invoice. The watcher orders invoices by their lowest payment number.
    tried INTEGER NOT NULL DEFAULT 0 CHECK (tried >= 0),
    UNIQUE (invoice_id, txid),
    CHECK ((place = 'mined') = (mined_height IS NOT NULL)),
    CHECK (place <> 'mined' OR seen_mined = 1)
) STRICT;

-- The height at which each transaction of the wallet was last handled. Written in the transaction
-- that applied it to every invoice it pays in the accounts the wallet had,
-- and removed when the wallet does not list it any more in a block it can still list.
CREATE TABLE detection (
    txid BLOB PRIMARY KEY NOT NULL CHECK (length(txid) = 32),
    height INTEGER NOT NULL CHECK (height >= 0),
    -- Whether the wallet had the account of every merchant then.
    every_account INTEGER NOT NULL CHECK (every_account IN (0, 1))
) STRICT;

-- Why an invoice is UNDER_REVIEW, written with that state. The row stays when the invoice leaves it.
CREATE TABLE review (
    invoice_id INTEGER PRIMARY KEY REFERENCES invoice (id),
    reason TEXT NOT NULL,
    -- What counts now, without the payments that do not.
    received_zat INTEGER NOT NULL CHECK (received_zat >= 0),
    at_tip INTEGER CHECK (at_tip >= 0)
) STRICT;

-- Every transaction in which a payment was found, the ones that do not count too.
CREATE TABLE review_tx (
    invoice_id INTEGER NOT NULL REFERENCES review (invoice_id),
    txid BLOB NOT NULL CHECK (length(txid) = 32),
    mined_height INTEGER CHECK (mined_height >= 0),
    PRIMARY KEY (invoice_id, txid)
) STRICT;

-- What the operator is told and no invoice counts.
CREATE TABLE reported (
    id INTEGER PRIMARY KEY,
    txid BLOB NOT NULL CHECK (length(txid) = 32),
    -- A report about a whole transaction has the pool 'transaction' and the action -1.
    pool TEXT NOT NULL,
    action INTEGER NOT NULL CHECK (action >= -1),
    -- Empty for a pool of which only the number of outputs is known, and for an amount that no row
    -- holds.
    value_zat INTEGER CHECK (value_zat >= 0),
    mined_height INTEGER CHECK (mined_height >= 0),
    reason TEXT NOT NULL,
    invoice_id INTEGER REFERENCES invoice (id),
    at_ms INTEGER NOT NULL,
    CHECK ((pool = 'transaction') = (action = -1))
) STRICT;

-- One report of a kind, also when the transaction is read again. Two empty invoice ids are the same
-- one here, and a transaction that concerns two invoices is reported for each.
CREATE UNIQUE INDEX reported_once
ON reported (txid, pool, action, reason, ifnull(invoice_id, 0));

-- One row: how far the chain was read.
CREATE TABLE scan (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    -- The last block the wallet read.
    scanned_height INTEGER CHECK (scanned_height >= 0),
    -- The last block up to which every payment was applied too. Empty until the first one: nothing is
    -- closed before. It is below scanned_height while a payment waits to be read.
    decided_height INTEGER CHECK (decided_height >= 0),
    -- The chain tip as it was last reported. The next answer replaces it, a lower one too.
    tip INTEGER CHECK (tip >= 0),
    tip_read_at_ms INTEGER,
    -- Counts the readings of the chain. It orders them, whatever tip they were made at.
    last_reading INTEGER NOT NULL DEFAULT 0 CHECK (last_reading >= 0),
    CHECK (decided_height IS NULL
        OR (scanned_height IS NOT NULL AND decided_height <= scanned_height)),
    CHECK ((tip IS NULL) = (tip_read_at_ms IS NULL))
) STRICT;

INSERT INTO scan (id) VALUES (1);

CREATE TRIGGER invoice_starts_created
BEFORE INSERT ON invoice
WHEN NEW.state IS NOT 'CREATED'
BEGIN
    SELECT RAISE(ABORT, 'an invoice starts as CREATED');
END;

-- The next states of spec/v1.md section 3. pay_core::invoice::State owns them; a test of db.rs
-- compares every pair. When they change, the next migration replaces this trigger.
CREATE TRIGGER invoice_state_moves_forward
BEFORE UPDATE ON invoice
WHEN NEW.state IS NOT OLD.state AND NOT (
    (OLD.state = 'CREATED' AND NEW.state IN ('UNDERPAID', 'SEEN', 'UNDER_REVIEW', 'EXPIRED'))
    OR (OLD.state = 'UNDERPAID' AND NEW.state IN ('SEEN', 'UNDER_REVIEW'))
    OR (OLD.state = 'SEEN' AND NEW.state IN ('CONFIRMED', 'UNDER_REVIEW'))
    OR (OLD.state = 'CONFIRMED' AND NEW.state IN ('SETTLING', 'SEEN', 'UNDER_REVIEW'))
    OR (OLD.state = 'UNDER_REVIEW' AND NEW.state = 'SEEN')
    OR (OLD.state = 'SETTLING'
        AND NEW.state IN ('SETTLED', 'FAILED_PAYOUT', 'PAYOUT_MISMATCH'))
    OR (OLD.state = 'FAILED_PAYOUT' AND NEW.state = 'SETTLING')
)
BEGIN
    SELECT RAISE(ABORT, 'the state of an invoice does not move this way');
END;
