-- Version 17: when OtherLook sent a reply to a message (Unix seconds), for "You replied to
-- this message on ...". NULL for a reply made elsewhere or before this version: that date
-- comes from the reply in Sent, found by its In-Reply-To.
ALTER TABLE messages ADD COLUMN answered_at INTEGER;
CREATE INDEX messages_in_reply_to ON messages(in_reply_to);

-- When Send Later began transmitting a message (Unix seconds), the time its Date header was
-- set to: what a message found sent after a restart was sent at, so its Sent copy and the
-- reply date match what went.
ALTER TABLE outbox ADD COLUMN transmitted_at INTEGER;
