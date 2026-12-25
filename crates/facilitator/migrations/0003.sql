-- Version 3: the calls of merchants that were accepted, so that none of them is accepted again.

-- A row is written in the transaction of what the call did, and goes once the time the call was
-- signed for is too old to be accepted anyway. The time limits are the server's (api.rs).
CREATE TABLE seen_request (
    -- The merchant and not its key id, which may change while an id is still remembered.
    merchant_id INTEGER NOT NULL REFERENCES merchant (id),
    -- As the caller sent it, within the lengths of spec/v1.md section 2.8.
    request_id TEXT NOT NULL CHECK (length(request_id) BETWEEN 22 AND 64),
    -- The time in the call, not the time it arrived.
    stamp_ms INTEGER NOT NULL CHECK (stamp_ms >= 0),
    PRIMARY KEY (merchant_id, request_id)
) STRICT, WITHOUT ROWID;

CREATE INDEX seen_request_by_stamp ON seen_request (stamp_ms);
