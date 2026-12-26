-- Grounded turn outcome attribution and policy-version tracking for closed-loop tuning.
ALTER TABLE turns ADD COLUMN policy_version TEXT;
ALTER TABLE turns ADD COLUMN outcome_score REAL;
ALTER TABLE turns ADD COLUMN verifier_passed INTEGER;

CREATE INDEX IF NOT EXISTS idx_turns_project_policy_started
    ON turns(project, policy_version, started_at);
