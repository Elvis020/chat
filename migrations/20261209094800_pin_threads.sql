-- Optional timestamp (ms since epoch) recording when a thread was pinned to the
-- sidebar's Pinned section. NULL means not pinned.
ALTER TABLE threads ADD COLUMN pinned_at INTEGER;
