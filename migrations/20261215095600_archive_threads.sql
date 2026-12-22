-- Optional timestamp (ms since epoch) recording when a thread was archived
-- (e.g. after reaching its context limit). NULL means active/unarchived.
ALTER TABLE threads ADD COLUMN archived_at INTEGER;
