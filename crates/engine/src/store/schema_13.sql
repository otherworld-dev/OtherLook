-- Version 13: settings sync. Local state only; nothing in here is a secret.

-- Every signature, template and rule gets a random id that is the same on every device, so the
-- same item can be recognised across machines. Existing rows are numbered here; new rows get
-- one when they are inserted.
ALTER TABLE signatures ADD COLUMN sync_id TEXT;
ALTER TABLE templates ADD COLUMN sync_id TEXT;
ALTER TABLE rules ADD COLUMN sync_id TEXT;
UPDATE signatures SET sync_id = lower(hex(randomblob(16)));
UPDATE templates SET sync_id = lower(hex(randomblob(16)));
UPDATE rules SET sync_id = lower(hex(randomblob(16)));
CREATE UNIQUE INDEX signatures_sync_id ON signatures (sync_id);
CREATE UNIQUE INDEX templates_sync_id ON templates (sync_id);
CREATE UNIQUE INDEX rules_sync_id ON rules (sync_id);

-- Which accounts the user chose to sync, per account kind ('mail' or 'dav'). `local_id` is
-- this machine's row id.
CREATE TABLE sync_accounts (
    kind TEXT NOT NULL CHECK (kind IN ('mail', 'dav')),
    local_id INTEGER NOT NULL,
    synced INTEGER NOT NULL,
    PRIMARY KEY (kind, local_id)
);

-- What was last pushed or applied for each item. `digest` is a keyed digest of that plaintext
-- (its kind, then an HMAC-SHA256 under a key derived from the space key, never a plain hash,
-- as payloads hold passwords; free text otherwise: a marker can stand in for it), so a local
-- change shows up as a different digest.
CREATE TABLE sync_state (
    item_id TEXT PRIMARY KEY,
    seq INTEGER NOT NULL,
    modified INTEGER NOT NULL,
    digest TEXT NOT NULL
);

-- Items the user chose to keep out of sync.
CREATE TABLE sync_exclusions (
    item_id TEXT PRIMARY KEY,
    label TEXT NOT NULL
);
