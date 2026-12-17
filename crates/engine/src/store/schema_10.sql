-- Version 10: Send Later holds a message that's long overdue.

-- A scheduled message found more than six hours past its time (OtherLook was closed, or the
-- computer asleep) isn't sent then: it waits as 'held_overdue' for the user to send it now,
-- edit it or drop it. SQLite can't change a CHECK constraint, so the table is rebuilt with
-- the new status allowed; every row and id is kept.
CREATE TABLE outbox_v10 (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id    INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    raw           BLOB NOT NULL,
    draft_raw     BLOB NOT NULL,
    envelope_from TEXT NOT NULL,
    recipients    TEXT NOT NULL,   -- JSON array of addresses (To, Cc and Bcc)
    message_id    TEXT,            -- of `raw`, no angle brackets
    subject       TEXT NOT NULL DEFAULT '',
    to_display    TEXT NOT NULL DEFAULT '',
    send_at       INTEGER NOT NULL,
    created_at    INTEGER NOT NULL,
    status        TEXT NOT NULL DEFAULT 'scheduled'
        CHECK (status IN ('scheduled', 'sending', 'transmitting', 'sent', 'unconfirmed', 'failed', 'held_overdue')),
    attempts      INTEGER NOT NULL DEFAULT 0,
    next_attempt  INTEGER,
    last_error    TEXT,
    needs_check   INTEGER NOT NULL DEFAULT 0
);
INSERT INTO outbox_v10 (id, account_id, raw, draft_raw, envelope_from, recipients, message_id, subject, to_display,
    send_at, created_at, status, attempts, next_attempt, last_error, needs_check)
SELECT id, account_id, raw, draft_raw, envelope_from, recipients, message_id, subject, to_display,
    send_at, created_at, status, attempts, next_attempt, last_error, needs_check
FROM outbox;
DROP TABLE outbox;
ALTER TABLE outbox_v10 RENAME TO outbox;
CREATE INDEX outbox_due ON outbox(status, send_at);