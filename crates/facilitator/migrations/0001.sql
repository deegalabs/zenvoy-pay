-- Version 1: merchants and their invoices. A migration is never edited after it was released; the
-- next change is the next file.

CREATE TABLE merchant (
    id INTEGER PRIMARY KEY,
    -- Names the file with the merchant's request key. The key itself is never in this database.
    key_id TEXT NOT NULL UNIQUE,
    -- The wallet account whose viewing key reads the merchant's payments.
    account INTEGER NOT NULL CHECK (account >= 0),
    diversifier_index INTEGER NOT NULL CHECK (diversifier_index >= 0),
    -- The Unified Address as it was issued, character for character.
    address TEXT NOT NULL UNIQUE,
    -- The raw Orchard receiver of that address.
    receiver BLOB NOT NULL UNIQUE CHECK (length(receiver) = 43),
    -- The account on the payout chain, as the settlement adapter writes it.
    payee TEXT NOT NULL,
    open_cap INTEGER NOT NULL CHECK (open_cap > 0),
    daily_count_cap INTEGER NOT NULL CHECK (daily_count_cap > 0),
    daily_value_cap_zat INTEGER NOT NULL CHECK (daily_value_cap_zat > 0),
    created_at_ms INTEGER NOT NULL,
    UNIQUE (account, diversifier_index)
) STRICT;

-- A payer may hold the address for as long as an invoice lives, so a merchant keeps its id, its place
-- in the wallet and its address. The key id, the payee and the caps may change. The old and the new
-- values are compared, whatever name the statement gives the column: the row id has three.
CREATE TRIGGER merchant_address_is_fixed
BEFORE UPDATE ON merchant
WHEN NEW.id IS NOT OLD.id
    OR NEW.account IS NOT OLD.account
    OR NEW.diversifier_index IS NOT OLD.diversifier_index
    OR NEW.address IS NOT OLD.address
    OR NEW.receiver IS NOT OLD.receiver
BEGIN
    SELECT RAISE(ABORT, 'the address of a merchant never changes');
END;

-- A statement that replaces a row deletes it first. That runs this trigger only on a connection with
-- recursive_triggers on, which every connection of the service has (db.rs).
CREATE TRIGGER merchant_is_kept
BEFORE DELETE ON merchant
BEGIN
    SELECT RAISE(ABORT, 'a merchant is never deleted');
END;

CREATE TABLE invoice (
    id INTEGER PRIMARY KEY,
    nonce TEXT NOT NULL UNIQUE CHECK (length(nonce) = 22),
    merchant_id INTEGER NOT NULL REFERENCES merchant (id),
    request_digest BLOB NOT NULL CHECK (length(request_digest) = 32),
    amount_zat INTEGER NOT NULL CHECK (amount_zat > 0),
    -- CAIP-2 name of the chain the payer pays on.
    network TEXT NOT NULL,
    -- The fixed rate at issue: smallest units of the payout token for one ZEC, as decimal text.
    rate TEXT NOT NULL,
    -- The next four are what the payout is made of, as the settlement adapter gave them at issue.
    payout_amount TEXT NOT NULL,
    payee TEXT NOT NULL,
    deployment TEXT NOT NULL,
    nonce_hash BLOB NOT NULL UNIQUE CHECK (length(nonce_hash) = 32),
    invoice_key BLOB NOT NULL UNIQUE CHECK (length(invoice_key) = 32),
    issued_height INTEGER NOT NULL CHECK (issued_height >= 0),
    -- E and L of spec/v1.md section 2.4, computed once.
    deadline INTEGER NOT NULL CHECK (deadline >= issued_height),
    lifetime INTEGER NOT NULL CHECK (lifetime >= deadline),
    issued_at_ms INTEGER NOT NULL,
    closes_at_ms INTEGER NOT NULL,
    state TEXT NOT NULL
) STRICT;

CREATE INDEX invoice_by_merchant ON invoice (merchant_id, state);

-- What an invoice was issued with is what it is checked and paid with.
-- Every column but the state.
CREATE TRIGGER invoice_terms_are_fixed
BEFORE UPDATE ON invoice
WHEN NEW.id IS NOT OLD.id
    OR NEW.nonce IS NOT OLD.nonce
    OR NEW.merchant_id IS NOT OLD.merchant_id
    OR NEW.request_digest IS NOT OLD.request_digest
    OR NEW.amount_zat IS NOT OLD.amount_zat
    OR NEW.network IS NOT OLD.network
    OR NEW.rate IS NOT OLD.rate
    OR NEW.payout_amount IS NOT OLD.payout_amount
    OR NEW.payee IS NOT OLD.payee
    OR NEW.deployment IS NOT OLD.deployment
    OR NEW.nonce_hash IS NOT OLD.nonce_hash
    OR NEW.invoice_key IS NOT OLD.invoice_key
    OR NEW.issued_height IS NOT OLD.issued_height
    OR NEW.deadline IS NOT OLD.deadline
    OR NEW.lifetime IS NOT OLD.lifetime
    OR NEW.issued_at_ms IS NOT OLD.issued_at_ms
    OR NEW.closes_at_ms IS NOT OLD.closes_at_ms
BEGIN
    SELECT RAISE(ABORT, 'the terms of an invoice never change');
END;

-- A nonce that was issued stays taken, so its row stays. The migration that brings the removal of old
-- invoices replaces this trigger with the rule of that removal.
CREATE TRIGGER invoice_is_kept
BEFORE DELETE ON invoice
BEGIN
    SELECT RAISE(ABORT, 'an invoice is never deleted');
END;
