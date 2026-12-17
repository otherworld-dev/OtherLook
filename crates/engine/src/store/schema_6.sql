-- Version 6: safer Nextcloud sync.

-- A hash of the server text a local change is based on (what we last fetched or pushed),
-- so a change to an object whose ETag we never learned is only written over the copy it
-- was made from.
ALTER TABLE dav_objects ADD COLUMN base_hash TEXT;

-- A move to another collection is a new object there plus a delete of the original. The
-- new row names the original here; the original's DELETE waits until the new object is on
-- the server, and if the server refuses it the original comes back as it was
-- (`moved_from_dirty`).
ALTER TABLE dav_objects ADD COLUMN moved_from INTEGER;
ALTER TABLE dav_objects ADD COLUMN moved_from_dirty TEXT;
CREATE INDEX dav_objects_moved ON dav_objects(moved_from) WHERE moved_from IS NOT NULL;

-- How many listings in a row a collection has been missing from. It's only removed (with
-- its contents) after two, and never while it holds unpushed changes.
ALTER TABLE collections ADD COLUMN missing_count INTEGER NOT NULL DEFAULT 0;

-- Ticked in the To-Do List (separately from the calendar list's `visible`).
ALTER TABLE collections ADD COLUMN tasks_visible INTEGER NOT NULL DEFAULT 1;

-- Occurrences longer than 366 days, found apart from the capped look-back of a range query.
CREATE INDEX event_instances_long ON event_instances(start) WHERE end - start > 31622400;

-- The user's answer to the invitation in an email, so the reading pane still knows it after
-- a decline removed the event.
CREATE TABLE invitation_answers (
    message_id  INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    status      TEXT NOT NULL,
    answered_at INTEGER NOT NULL
);
