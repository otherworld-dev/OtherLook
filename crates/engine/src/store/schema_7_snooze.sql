-- Version 7: snooze and send later.

-- Snoozed mail waits in the account's Snoozed folder (role 'snoozed') until `wake_at`. Keyed
-- by Message-ID, not local id: sync may re-create a message's row once its move is replayed.
-- `woken_at` is set when it comes back to the Inbox, so the list can say "Snoozed" for a
-- while afterwards.
CREATE TABLE snoozes (
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    message_id TEXT NOT NULL,   -- Message-ID header, no angle brackets
    wake_at    INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    woken_at   INTEGER,
    PRIMARY KEY (account_id, message_id)
);
CREATE INDEX snoozes_due ON snoozes(wake_at) WHERE woken_at IS NULL;

-- Send Later. The message is built when it's scheduled; `raw` is what goes to SMTP and Sent
-- (no Bcc header), `draft_raw` keeps Bcc for Edit, which turns it back into a draft.
--
-- `status` moves scheduled -> sending (claimed, before SMTP) -> transmitting (just before the
-- message itself goes) -> sent (the server took it; the Sent copy is next) -> row deleted.
-- After a crash `needs_check` is set on rows left mid-way: Sent is searched for their
-- Message-ID before anything else happens to them, so nothing is sent twice.
CREATE TABLE outbox (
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
        CHECK (status IN ('scheduled', 'sending', 'transmitting', 'sent', 'unconfirmed', 'failed')),
    attempts      INTEGER NOT NULL DEFAULT 0,
    next_attempt  INTEGER,
    last_error    TEXT,
    needs_check   INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX outbox_due ON outbox(status, send_at);
