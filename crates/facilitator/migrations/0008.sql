-- Version 8: when a restore of the database refused an invoice, so that it is not served again.

-- Null until then. A restored file does not hold what was served after the backup. It is no state
-- (spec/v1.md section 3): the state goes on as if the invoice had not been refused.
ALTER TABLE invoice ADD COLUMN refused_at_ms INTEGER CHECK (refused_at_ms >= 0);

-- The two triggers act on an update. An insert that sets the mark is not refused; no code does one.
CREATE TRIGGER invoice_is_refused_once
BEFORE UPDATE ON invoice
WHEN NEW.refused_at_ms IS NOT OLD.refused_at_ms
    AND (OLD.refused_at_ms IS NOT NULL OR NEW.served_at_ms IS NOT NULL)
BEGIN
    SELECT RAISE(ABORT, 'an invoice is refused once, and never when it was served');
END;

CREATE TRIGGER invoice_refused_is_never_served
BEFORE UPDATE ON invoice
WHEN OLD.refused_at_ms IS NOT NULL AND NEW.served_at_ms IS NOT OLD.served_at_ms
BEGIN
    SELECT RAISE(ABORT, 'an invoice that was refused is never marked as served');
END;
