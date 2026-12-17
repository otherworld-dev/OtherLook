-- Version 2: messages sync couldn't fetch or parse. They are left out of later passes for a
-- day (see sync.rs) instead of blocking every pass that tries them again.

CREATE TABLE skipped_uids (
    folder_id INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid       INTEGER NOT NULL,
    reason    TEXT NOT NULL,
    at        INTEGER NOT NULL,  -- Unix seconds of the last failed attempt
    PRIMARY KEY (folder_id, uid)
);
