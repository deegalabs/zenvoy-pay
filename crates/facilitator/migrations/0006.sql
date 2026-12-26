-- Version 6: the latest time at which a call was accepted, so that a clock that is set back does not
-- make a call new whose id was let go.

CREATE TABLE accepted (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    -- By the clock of the server, and not the time in the call. It goes back only to 0 (`0009.sql`).
    latest_ms INTEGER NOT NULL CHECK (latest_ms >= 0)
) STRICT;

INSERT INTO accepted (id, latest_ms) VALUES (1, 0);
