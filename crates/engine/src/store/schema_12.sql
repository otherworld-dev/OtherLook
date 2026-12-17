-- Version 12: a separate sign-in for the outgoing (SMTP) server.

-- `smtp_auth` is 'same' (sign in with the incoming server's user name and password, what
-- every account had before), 'separate' (`smtp_username` and its own password, kept in the
-- keychain as `smtp:<scope>:<id>`) or 'none' (no sign-in). Passwords never go in here.
ALTER TABLE accounts ADD COLUMN smtp_auth TEXT NOT NULL DEFAULT 'same';
ALTER TABLE accounts ADD COLUMN smtp_username TEXT NOT NULL DEFAULT '';
