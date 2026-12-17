-- Version 9: meeting mail waiting to go.

-- Saving a meeting the user organises works out every message it calls for (an invitation or
-- update, a cancellation) and stores them here, built and ready, in the same transaction that
-- writes the event. They're sent from here, oldest first, and marked as they go, so a send
-- that fails part-way is finished later ("Send Update" again, or the next start) without
-- working anything out again from the event, which by then already has the change.
--
-- `status` moves pending -> transmitting (just before the message itself goes) -> sent. A
-- message the server took but never confirmed, or one left `transmitting` when OtherLook
-- stopped, becomes `unconfirmed`: it may have gone, so it's never sent again by itself.
CREATE TABLE IF NOT EXISTS meeting_mail (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    event_uid     TEXT NOT NULL,     -- the meeting's UID (its local id can change on a move)
    event_id      INTEGER,           -- its local id when it was saved
    account_id    INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    method        TEXT NOT NULL,     -- REQUEST or CANCEL
    subject       TEXT NOT NULL DEFAULT '',
    envelope_from TEXT NOT NULL,
    recipients    TEXT NOT NULL,     -- JSON array of addresses
    raw           BLOB NOT NULL,     -- the whole message, as it goes
    status        TEXT NOT NULL DEFAULT 'pending'
        CHECK (status IN ('pending', 'transmitting', 'sent', 'unconfirmed')),
    last_error    TEXT,
    created_at    INTEGER NOT NULL,
    updated_at    INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS meeting_mail_uid ON meeting_mail(event_uid, status);
CREATE INDEX IF NOT EXISTS meeting_mail_status ON meeting_mail(status);
