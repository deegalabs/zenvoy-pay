-- Version 7: the transactions that the wallet listed when scan.scanned_height was written, so that a
-- call compares a place with what the wallet knew at that height, and not with what was applied.

-- Written as a whole in the transaction that writes scan.scanned_height.
CREATE TABLE listed (
    txid BLOB PRIMARY KEY NOT NULL CHECK (length(txid) = 32),
    -- The block in which the wallet found it.
    height INTEGER NOT NULL CHECK (height >= 0)
) STRICT;
