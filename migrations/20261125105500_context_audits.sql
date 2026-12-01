-- Per-thread context breakdown and loaded-skills snapshots, saved alongside
-- threads so token depletion patterns and skill usage can be analyzed later.
CREATE TABLE context_audits (
    thread              INTEGER PRIMARY KEY REFERENCES threads(id) ON DELETE CASCADE,
    project             TEXT NOT NULL,
    agent               TEXT NOT NULL,
    updated_at          INTEGER NOT NULL,
    used_tokens         INTEGER NOT NULL,
    window_size         INTEGER NOT NULL,
    instructions_tokens INTEGER NOT NULL,
    skills_tokens       INTEGER NOT NULL,
    tool_output_tokens  INTEGER NOT NULL,
    conversation_tokens INTEGER NOT NULL,
    system_tokens       INTEGER NOT NULL,
    loaded_skills       TEXT NOT NULL,
    available_skills    INTEGER NOT NULL,
    frontmatter_tokens  INTEGER NOT NULL,
    top_contributors    TEXT NOT NULL
);

CREATE INDEX context_audits_updated_idx ON context_audits(updated_at DESC);
