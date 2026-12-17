-- Version 5: mail integrations for Nextcloud.

-- An answered meeting invitation is pushed with `Schedule-Reply: F` (RFC 6638), so
-- Nextcloud doesn't send its own reply to the organiser as well as OtherLook's. Cleared once
-- the change is on the server (or the server's copy wins).
ALTER TABLE dav_objects ADD COLUMN no_schedule INTEGER NOT NULL DEFAULT 0;

-- Every address a message was from, to or copied to (lower-cased), for "recent mail with"
-- on a contact card. Kept by triggers from messages.from_email / to_json / cc_json.
CREATE TABLE message_addresses (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    email      TEXT NOT NULL
);
CREATE INDEX message_addresses_email ON message_addresses(email, message_id);
CREATE INDEX message_addresses_message ON message_addresses(message_id);

INSERT INTO message_addresses (message_id, email)
    SELECT id, lower(trim(from_email)) FROM messages WHERE trim(from_email) <> ''
    UNION
    SELECT m.id, lower(trim(json_extract(j.value, '$.email')))
      FROM messages m, json_each(CASE WHEN json_valid(m.to_json) THEN m.to_json ELSE '[]' END) j
     WHERE trim(COALESCE(json_extract(j.value, '$.email'), '')) <> ''
    UNION
    SELECT m.id, lower(trim(json_extract(j.value, '$.email')))
      FROM messages m, json_each(CASE WHEN json_valid(m.cc_json) THEN m.cc_json ELSE '[]' END) j
     WHERE trim(COALESCE(json_extract(j.value, '$.email'), '')) <> '';

CREATE TRIGGER message_addresses_ai AFTER INSERT ON messages BEGIN
    INSERT INTO message_addresses (message_id, email)
        SELECT new.id, lower(trim(new.from_email)) WHERE trim(new.from_email) <> ''
        UNION
        SELECT new.id, lower(trim(json_extract(j.value, '$.email')))
          FROM json_each(CASE WHEN json_valid(new.to_json) THEN new.to_json ELSE '[]' END) j
         WHERE trim(COALESCE(json_extract(j.value, '$.email'), '')) <> ''
        UNION
        SELECT new.id, lower(trim(json_extract(j.value, '$.email')))
          FROM json_each(CASE WHEN json_valid(new.cc_json) THEN new.cc_json ELSE '[]' END) j
         WHERE trim(COALESCE(json_extract(j.value, '$.email'), '')) <> '';
END;

CREATE TRIGGER message_addresses_au AFTER UPDATE OF from_email, to_json, cc_json ON messages
WHEN old.from_email IS NOT new.from_email OR old.to_json IS NOT new.to_json OR old.cc_json IS NOT new.cc_json
BEGIN
    DELETE FROM message_addresses WHERE message_id = new.id;
    INSERT INTO message_addresses (message_id, email)
        SELECT new.id, lower(trim(new.from_email)) WHERE trim(new.from_email) <> ''
        UNION
        SELECT new.id, lower(trim(json_extract(j.value, '$.email')))
          FROM json_each(CASE WHEN json_valid(new.to_json) THEN new.to_json ELSE '[]' END) j
         WHERE trim(COALESCE(json_extract(j.value, '$.email'), '')) <> ''
        UNION
        SELECT new.id, lower(trim(json_extract(j.value, '$.email')))
          FROM json_each(CASE WHEN json_valid(new.cc_json) THEN new.cc_json ELSE '[]' END) j
         WHERE trim(COALESCE(json_extract(j.value, '$.email'), '')) <> '';
END;
