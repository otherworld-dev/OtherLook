-- Version 3: the HIGHESTMODSEQ (CONDSTORE, RFC 7162) a folder's flags were last synced up to,
-- so later passes only ask for flags changed since. NULL: fetch every message's flags.

ALTER TABLE folders ADD COLUMN highestmodseq INTEGER;
