-- Each thread owns the exclusions that applied at creation. Existing threads
-- keep the historical default: all skills enabled.
ALTER TABLE threads ADD COLUMN disabled_skills TEXT NOT NULL DEFAULT '[]';
