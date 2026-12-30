-- Version 9: how often the time of the last accepted call was set back, and which keys were used, so
-- that a start can tell a key from before a reset. No command starts the service yet, so no deployed
-- database holds a call from before this version.

-- The triggers of this file stop a mistake and a defect of the code. They do not stop an operator who
-- writes SQL: whoever can write to the file can drop them.

-- How many times `latest_ms` was set back to 0.
ALTER TABLE accepted ADD COLUMN resets INTEGER NOT NULL DEFAULT 0 CHECK (resets >= 0);

-- 1 when a call was accepted before this version. Its key is not known then, whichever are written down
-- later, so the time is never set back. The ids that are still kept tell of a call when the time is 0.
ALTER TABLE accepted ADD COLUMN keys_unknown INTEGER NOT NULL DEFAULT 0 CHECK (keys_unknown IN (0, 1));
UPDATE accepted SET keys_unknown = 1
WHERE latest_ms > 0 OR EXISTS (SELECT 1 FROM seen_request);

CREATE TRIGGER accepted_time_goes_forward
BEFORE UPDATE ON accepted
WHEN (NEW.keys_unknown = OLD.keys_unknown
    AND ((NEW.resets = OLD.resets AND NEW.latest_ms >= OLD.latest_ms)
        OR (NEW.resets = OLD.resets + 1 AND NEW.latest_ms = 0 AND OLD.latest_ms > 0))) IS NOT TRUE
BEGIN
    SELECT RAISE(ABORT, 'the time of the last accepted call goes back only to 0, and only by the command facilitator clock-reset');
END;

CREATE TRIGGER accepted_is_kept
BEFORE DELETE ON accepted
BEGIN
    SELECT RAISE(ABORT, 'the time of the last accepted call is never deleted');
END;

-- Its one row is there since version 6. This also stops a statement that would replace it.
CREATE TRIGGER accepted_is_one_row
BEFORE INSERT ON accepted
BEGIN
    SELECT RAISE(ABORT, 'the time of the last accepted call has one row');
END;

-- The keys under which a call was accepted. A row says nothing of a key to who does not have it.
CREATE TABLE used_key (
    -- Made from the key by `merchant-client`. The key itself is never in this database.
    fingerprint BLOB PRIMARY KEY CHECK (length(fingerprint) = 32),
    -- Whose key it was at that call. The service takes the key for this merchant only.
    merchant_id INTEGER NOT NULL REFERENCES merchant (id),
    -- `accepted.resets` at the first call that was accepted under the key.
    resets INTEGER NOT NULL CHECK (resets >= 0)
-- So the fingerprint is all that a row can be replaced by, and the triggers below look at it.
) STRICT, WITHOUT ROWID;

CREATE TRIGGER used_key_never_changes
BEFORE UPDATE ON used_key
BEGIN
    SELECT RAISE(ABORT, 'a used key never changes');
END;

CREATE TRIGGER used_key_is_kept
BEFORE DELETE ON used_key
BEGIN
    SELECT RAISE(ABORT, 'a used key is never deleted');
END;

CREATE TRIGGER used_key_is_written_once
BEFORE INSERT ON used_key
WHEN EXISTS (SELECT 1 FROM used_key WHERE fingerprint = NEW.fingerprint)
BEGIN
    SELECT RAISE(ABORT, 'a used key is written once');
END;
