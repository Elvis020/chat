-- Bitemporal ACE delta-curated per-project memory bullets (Tier-1 frozen snapshots & Tier-3 scoped rules).
CREATE TABLE IF NOT EXISTS ace_memory_bullets (
    id TEXT PRIMARY KEY,
    project_root TEXT NOT NULL,
    kind TEXT NOT NULL,
    scope_glob TEXT NOT NULL DEFAULT '',
    rule_text TEXT NOT NULL,
    evidence_turn_id INTEGER,
    manifest_hash TEXT,
    helpful_count INTEGER NOT NULL DEFAULT 1,
    harmful_count INTEGER NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT 'staged',
    valid_from INTEGER NOT NULL,
    valid_until INTEGER,
    last_used_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_ace_memory_project_state
    ON ace_memory_bullets(project_root, state, valid_until, kind);
