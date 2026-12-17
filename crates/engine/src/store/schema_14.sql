-- Version 14: a yearly rule with BYMONTHDAY and no BYMONTH (as Samsung Calendar writes them)
-- now repeats once a year in DTSTART's month, as Nextcloud has it, not every month. Drop the
-- occurrences of repeating events and close the materialised window up to nothing, so they
-- are expanded again the next time the calendar is listed, synced or checked for reminders.
DELETE FROM event_instances WHERE object_id IN (SELECT id FROM dav_objects WHERE is_recurring = 1);
UPDATE dav_state SET value = (SELECT value FROM dav_state WHERE key = 'window_from') WHERE key = 'window_to';
