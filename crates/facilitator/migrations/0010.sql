-- Version 10: the order in which a step asks for the transactions of the wallet's list.

-- The number (scan.last_reading) at which the transaction last had its turn. Until it had one, it is the
-- number after the last one that was taken when the transaction came on the list, or 0 for one from before
-- this version. It stays when the list is written again.
ALTER TABLE listed ADD COLUMN tried INTEGER NOT NULL DEFAULT 0 CHECK (tried >= 0);
