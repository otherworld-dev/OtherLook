-- Version 8: bodies fetched on demand, and folders whose messages aren't downloaded.

-- A large message's first sync keeps a skeleton instead of its whole source: the headers,
-- the text parts (up to 256 KB each), meeting invitations and small inline pictures, with
-- every other part left empty (see partial.rs). The rest is fetched when it's needed.
-- 0: `raw` is the complete message (every row before this version).
-- 1: a skeleton: attachments still to be fetched.
-- 2: a skeleton whose text was cut short as well.
ALTER TABLE message_raw ADD COLUMN partial INTEGER NOT NULL DEFAULT 0;

-- A folder holding copies of mail kept in the other folders: 'all' (SPECIAL-USE \All,
-- Gmail's All Mail) or 'flagged' (\Flagged, Gmail's Starred). NULL for ordinary folders.
ALTER TABLE folders ADD COLUMN aggregate TEXT;

-- The user's choice to download this folder's messages (1) or not (0). NULL: the default,
-- which downloads every folder except an aggregate one.
ALTER TABLE folders ADD COLUMN download INTEGER;
