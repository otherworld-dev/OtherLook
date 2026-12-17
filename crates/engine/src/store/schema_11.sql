-- Version 11: who is sending a scheduled message.

-- Claiming a message for sending records the claiming scheduler's random token (`owner`,
-- new each time a scheduler starts) and the time (`claimed_at`), refreshed every half
-- minute while it's being sent. Another OtherLook on the same database only treats a
-- message left mid-send as abandoned (and looks for it in Sent) once it isn't its own and
-- that heartbeat is more than two minutes old, so two copies running at once never both
-- send it.
ALTER TABLE outbox ADD COLUMN owner TEXT;
ALTER TABLE outbox ADD COLUMN claimed_at INTEGER;