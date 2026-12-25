-- Version 4: when an invoice was served, so that none is served twice.

-- Null until then. Serving is not a state (spec/v1.md section 3): the state goes on as if the
-- request had not been served.
ALTER TABLE invoice ADD COLUMN served_at_ms INTEGER CHECK (served_at_ms >= 0);

CREATE TRIGGER invoice_is_served_once
BEFORE UPDATE ON invoice
WHEN OLD.served_at_ms IS NOT NULL AND NEW.served_at_ms IS NOT OLD.served_at_ms
BEGIN
    SELECT RAISE(ABORT, 'an invoice is served once');
END;
