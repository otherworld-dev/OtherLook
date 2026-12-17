-- Version 4: Nextcloud (CardDAV / CalDAV) accounts, their address books and calendars, and
-- the contacts, events and tasks in them. App passwords live in the keychain, never here.

CREATE TABLE dav_accounts (
    id                   INTEGER PRIMARY KEY,
    name                 TEXT NOT NULL,
    server_url           TEXT NOT NULL,
    username             TEXT NOT NULL,
    accept_invalid_certs INTEGER NOT NULL DEFAULT 0,
    carddav_home         TEXT,   -- normalised paths found by discovery
    caldav_home          TEXT,
    principal            TEXT,
    sort_order           INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE collections (
    id              INTEGER PRIMARY KEY,
    dav_account_id  INTEGER NOT NULL REFERENCES dav_accounts(id) ON DELETE CASCADE,
    kind            TEXT NOT NULL CHECK (kind IN ('addressBook', 'calendar')),
    href            TEXT NOT NULL,   -- normalised server path, ending in "/"
    url             TEXT NOT NULL,   -- the same, as a full URL
    name            TEXT NOT NULL,
    color           TEXT,
    read_only       INTEGER NOT NULL DEFAULT 0,
    supports_events INTEGER NOT NULL DEFAULT 0,
    supports_tasks  INTEGER NOT NULL DEFAULT 0,
    visible         INTEGER NOT NULL DEFAULT 1,
    ctag            TEXT,            -- as of the last completed pull
    sync_token      TEXT,            -- RFC 6578; NULL: none yet, or the server lost ours
    last_sync       INTEGER,
    UNIQUE (dav_account_id, href)
);

-- One vCard or iCalendar object. `raw` is exactly what the server has (or, when dirty, what
-- we'll send); the other columns are parsed from it for listing.
CREATE TABLE dav_objects (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
    href          TEXT NOT NULL,       -- normalised server path
    etag          TEXT,                -- NULL until the server has it
    uid           TEXT NOT NULL DEFAULT '',
    kind          TEXT NOT NULL CHECK (kind IN ('contact', 'event', 'task', 'other')),
    raw           TEXT NOT NULL,
    dirty         TEXT NOT NULL DEFAULT 'none' CHECK (dirty IN ('none', 'new', 'modified', 'deleted')),
    local_rev     INTEGER NOT NULL DEFAULT 0,  -- bumped by every local edit
    dirty_at      INTEGER,             -- dirty: not pushed before this (Unix seconds)
    push_attempts INTEGER NOT NULL DEFAULT 0,
    -- Listing, all kinds: contact display name or event/task summary.
    title         TEXT NOT NULL DEFAULT '',
    sort_key      TEXT NOT NULL DEFAULT '',
    -- Contacts.
    email         TEXT,
    organization  TEXT,
    job_title     TEXT,
    phone         TEXT,
    groups_json   TEXT NOT NULL DEFAULT '[]',
    has_photo     INTEGER NOT NULL DEFAULT 0,
    -- Events (the series' first occurrence) and tasks.
    start         INTEGER,
    end           INTEGER,
    all_day       INTEGER NOT NULL DEFAULT 0,
    is_recurring  INTEGER NOT NULL DEFAULT 0,
    alarms_json   TEXT,                -- NULL: no reminders
    due           INTEGER,
    completed     INTEGER NOT NULL DEFAULT 0,
    priority      INTEGER NOT NULL DEFAULT 0,
    parent_uid    TEXT,
    search_text   TEXT NOT NULL DEFAULT '',
    UNIQUE (collection_id, href)
);
CREATE INDEX dav_objects_list ON dav_objects(kind, collection_id, sort_key);
CREATE INDEX dav_objects_uid ON dav_objects(uid);
CREATE INDEX dav_objects_tasks ON dav_objects(kind, completed, due);
CREATE INDEX dav_objects_dirty ON dav_objects(dirty_at) WHERE dirty <> 'none';

-- Occurrences of events, materialised for the window in dav_state (window_from ..
-- window_to; non-recurring events are always in). list_events grows the window on demand.
CREATE TABLE event_instances (
    object_id     INTEGER NOT NULL REFERENCES dav_objects(id) ON DELETE CASCADE,
    collection_id INTEGER NOT NULL,
    start         INTEGER NOT NULL,
    end           INTEGER NOT NULL,
    recurrence_id INTEGER,
    all_day       INTEGER NOT NULL DEFAULT 0,
    title         TEXT NOT NULL DEFAULT '',
    location      TEXT NOT NULL DEFAULT '',
    has_attendees INTEGER NOT NULL DEFAULT 0,
    my_status     TEXT,
    show_as       TEXT NOT NULL DEFAULT 'busy'
);
CREATE INDEX event_instances_start ON event_instances(start);
CREATE INDEX event_instances_object ON event_instances(object_id);

-- Contact search (rowid = dav_objects.id), kept by store/dav.rs.
CREATE VIRTUAL TABLE contacts_fts USING fts5(text, tokenize = 'unicode61 remove_diacritics 2');

-- Every email address of every contact, for autocomplete and "who is this sender".
CREATE TABLE contact_emails (
    object_id INTEGER NOT NULL REFERENCES dav_objects(id) ON DELETE CASCADE,
    email     TEXT NOT NULL,   -- lower-cased
    name      TEXT NOT NULL DEFAULT ''
);
CREATE INDEX contact_emails_email ON contact_emails(email);
CREATE INDEX contact_emails_object ON contact_emails(object_id);

CREATE TRIGGER dav_objects_ad AFTER DELETE ON dav_objects BEGIN
    DELETE FROM contacts_fts WHERE rowid = old.id;
END;

-- Small bits of DAV state: window_from / window_to (materialised instances), max_span.
CREATE TABLE dav_state (
    key   TEXT PRIMARY KEY,
    value INTEGER NOT NULL
);
