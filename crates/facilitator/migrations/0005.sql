-- Version 5: the invoices a merchant was issued in the last day are counted at each issue.

CREATE INDEX invoice_by_issue ON invoice (merchant_id, issued_at_ms);
