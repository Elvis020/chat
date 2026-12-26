-- Per-project adaptive control-plane policies and anonymous cross-project Empirical-Bayes priors.
CREATE TABLE IF NOT EXISTS project_policies (
    project_root TEXT PRIMARY KEY,
    active_version TEXT NOT NULL,
    parent_version TEXT,
    active_policy_json TEXT NOT NULL,
    parent_policy_json TEXT,
    canary_active INTEGER NOT NULL DEFAULT 0,
    canary_started_at INTEGER,
    bandit_state_json TEXT NOT NULL,
    rollbacks INTEGER NOT NULL DEFAULT 0,
    updated_at INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS global_bandit_priors (
    arm_key TEXT PRIMARY KEY,
    alpha REAL NOT NULL,
    beta REAL NOT NULL,
    cost_sum REAL NOT NULL,
    cost_count INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
