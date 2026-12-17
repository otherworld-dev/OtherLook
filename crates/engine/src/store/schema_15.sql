-- Version 15: the message source a queued AppendCopy uploads (a move to another account),
-- kept out of the action's JSON so reading the queue stays quick however big the message.
-- IF NOT EXISTS: migration tests roll back to earlier versions and migrate again.
CREATE TABLE IF NOT EXISTS action_blobs (
    action_id INTEGER PRIMARY KEY REFERENCES actions(id) ON DELETE CASCADE,
    raw       BLOB NOT NULL
);
