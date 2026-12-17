-- OtherLook schema, version 1. Applied by Store::open when PRAGMA user_version = 0.

CREATE TABLE accounts (
    id                   INTEGER PRIMARY KEY,
    name                 TEXT NOT NULL,
    email                TEXT NOT NULL,
    display_name         TEXT NOT NULL,
    username             TEXT NOT NULL,
    imap_host            TEXT NOT NULL,
    imap_port            INTEGER NOT NULL,
    imap_security        TEXT NOT NULL,
    smtp_host            TEXT NOT NULL,
    smtp_port            INTEGER NOT NULL,
    smtp_security        TEXT NOT NULL,
    accept_invalid_certs INTEGER NOT NULL DEFAULT 0,
    color                TEXT,
    sort_order           INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE folders (
    id          INTEGER PRIMARY KEY,
    account_id  INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    path        TEXT NOT NULL,
    name        TEXT NOT NULL,
    delimiter   TEXT,
    role        TEXT,
    uidvalidity INTEGER,
    uidnext     INTEGER,
    last_sync   INTEGER,
    UNIQUE (account_id, path)
);
CREATE INDEX folders_role ON folders(account_id, role);

-- AUTOINCREMENT so a message id is never reused (ids live on in the action queue and the
-- external-content FTS index is keyed by rowid).
CREATE TABLE messages (
    id                INTEGER PRIMARY KEY AUTOINCREMENT,
    account_id        INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    folder_id         INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid               INTEGER,
    message_id_header TEXT,
    subject           TEXT NOT NULL DEFAULT '',
    from_name         TEXT NOT NULL DEFAULT '',
    from_email        TEXT NOT NULL DEFAULT '',
    to_json           TEXT NOT NULL DEFAULT '[]',
    cc_json           TEXT NOT NULL DEFAULT '[]',
    reply_to_json     TEXT NOT NULL DEFAULT '[]',
    to_display        TEXT NOT NULL DEFAULT '',
    date              INTEGER NOT NULL DEFAULT 0,
    snippet           TEXT NOT NULL DEFAULT '',
    body_text         TEXT NOT NULL DEFAULT '',
    body_html         TEXT,
    has_remote_images INTEGER NOT NULL DEFAULT 0,
    attachments_json  TEXT NOT NULL DEFAULT '[]',
    has_attachments   INTEGER NOT NULL DEFAULT 0,
    is_read           INTEGER NOT NULL DEFAULT 0,
    is_flagged        INTEGER NOT NULL DEFAULT 0,
    is_draft          INTEGER NOT NULL DEFAULT 0,
    is_answered       INTEGER NOT NULL DEFAULT 0,
    size              INTEGER NOT NULL DEFAULT 0,
    thread_id         TEXT NOT NULL DEFAULT '',
    in_reply_to       TEXT,
    references_json   TEXT NOT NULL DEFAULT '[]'
);
CREATE UNIQUE INDEX messages_folder_uid ON messages(folder_id, uid) WHERE uid IS NOT NULL;
CREATE INDEX messages_folder_date ON messages(folder_id, date);
CREATE INDEX messages_folder_from ON messages(folder_id, from_email);
CREATE INDEX messages_folder_read ON messages(folder_id, is_read);
CREATE INDEX messages_msgid ON messages(message_id_header);
CREATE INDEX messages_thread ON messages(account_id, thread_id);
CREATE INDEX messages_date ON messages(date);

CREATE TABLE message_raw (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    raw        BLOB NOT NULL
);

-- Full-text index over the messages table (external content, kept in sync by triggers).
CREATE VIRTUAL TABLE messages_fts USING fts5(
    subject, from_name, from_email, to_display, body_text,
    content = 'messages',
    content_rowid = 'id',
    tokenize = 'unicode61 remove_diacritics 2'
);

CREATE TRIGGER messages_fts_ai AFTER INSERT ON messages BEGIN
    INSERT INTO messages_fts(rowid, subject, from_name, from_email, to_display, body_text)
    VALUES (new.id, new.subject, new.from_name, new.from_email, new.to_display, new.body_text);
END;

CREATE TRIGGER messages_fts_ad AFTER DELETE ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, subject, from_name, from_email, to_display, body_text)
    VALUES ('delete', old.id, old.subject, old.from_name, old.from_email, old.to_display, old.body_text);
END;

CREATE TRIGGER messages_fts_au AFTER UPDATE OF subject, from_name, from_email, to_display, body_text
ON messages BEGIN
    INSERT INTO messages_fts(messages_fts, rowid, subject, from_name, from_email, to_display, body_text)
    VALUES ('delete', old.id, old.subject, old.from_name, old.from_email, old.to_display, old.body_text);
    INSERT INTO messages_fts(rowid, subject, from_name, from_email, to_display, body_text)
    VALUES (new.id, new.subject, new.from_name, new.from_email, new.to_display, new.body_text);
END;

-- Addresses seen in mail, for composer autocomplete. Counted once per stored message.
CREATE TABLE addresses (
    email TEXT PRIMARY KEY,  -- lower-cased
    name  TEXT NOT NULL DEFAULT '',
    uses  INTEGER NOT NULL DEFAULT 0
);

-- Action queue: local changes waiting to be replayed to the IMAP server.
CREATE TABLE actions (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    payload    TEXT NOT NULL,   -- JSON of model::Action
    attempts   INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    created_at INTEGER NOT NULL,
    status     TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'failed'))
);
CREATE INDEX actions_status ON actions(status, id);

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);

CREATE TABLE signatures (
    id            INTEGER PRIMARY KEY,
    name          TEXT NOT NULL,
    body_html     TEXT NOT NULL,
    account_id    INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
    default_new   INTEGER NOT NULL DEFAULT 0,
    default_reply INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE templates (
    id        INTEGER PRIMARY KEY,
    name      TEXT NOT NULL,
    subject   TEXT NOT NULL,
    body_html TEXT NOT NULL
);

CREATE TABLE rules (
    id         INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    from_email TEXT NOT NULL,  -- lower-cased
    action     TEXT NOT NULL,
    UNIQUE (account_id, from_email, action)
);
