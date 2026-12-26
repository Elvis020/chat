//! ACE-style delta-curated per-project memory with bitemporal validity
//! (Tier-2 autonomy).
//!
//! Stores learned project knowledge as atomic, ID-tagged bullets with
//! `helpful_count` / `harmful_count` counters and bitemporal validity windows
//! (`valid_from`, `valid_until`). Compiled during idle/session-end into a
//! deterministic, prompt-cache-safe Tier-1 Repo Snapshot (<=1,200 tokens,
//! zero timestamps/counters) frozen at Turn 1, plus lazy Tier-3 path-triggered
//! micro-rules.

use crate::self_tuning::ProjectPolicy;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::Path;

/// Hard cap on the compiled Tier-1 Repo Snapshot (~1,200 tokens at ~4 bytes/token).
pub const MAX_TIER1_SNAPSHOT_BYTES: usize = 4_800;
/// 14-day TTL for `AntiPattern` bullets to prevent false-negative lock-in.
pub const ANTI_PATTERN_TTL_MS: i64 = 14 * 86_400_000;

const MANIFEST_FILES: &[&str] = &[
    "Cargo.toml",
    "package.json",
    "pyproject.toml",
    "go.mod",
    "tsconfig.json",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MemoryKind {
    Command,
    Convention,
    AntiPattern,
    SkillTrigger,
}

impl MemoryKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Command => "command",
            Self::Convention => "convention",
            Self::AntiPattern => "anti_pattern",
            Self::SkillTrigger => "skill_trigger",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "command" => Self::Command,
            "anti_pattern" => Self::AntiPattern,
            "skill_trigger" => Self::SkillTrigger,
            _ => Self::Convention,
        }
    }

    const fn priority(self) -> u8 {
        match self {
            Self::Command => 0,
            Self::Convention => 1,
            Self::AntiPattern => 2,
            Self::SkillTrigger => 3,
        }
    }

    const fn section_label(self) -> &'static str {
        match self {
            Self::Command => "Verified commands",
            Self::Convention => "Project conventions",
            Self::AntiPattern => "Avoid",
            Self::SkillTrigger => "Skill triggers",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BulletState {
    Staged,
    Active,
    Deprecated,
    RolledBack,
}

impl BulletState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Staged => "staged",
            Self::Active => "active",
            Self::Deprecated => "deprecated",
            Self::RolledBack => "rolled_back",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "active" => Self::Active,
            "deprecated" => Self::Deprecated,
            "rolled_back" => Self::RolledBack,
            _ => Self::Staged,
        }
    }
}

/// Atomic, ID-tagged ACE memory bullet with bitemporal validity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AceBullet {
    pub id: String,
    pub project_root: String,
    pub kind: MemoryKind,
    /// Empty string = repo-wide Tier-1 candidate; non-empty = Tier-3 path-triggered rule.
    pub scope_glob: String,
    pub rule_text: String,
    pub evidence_turn_id: Option<i64>,
    pub manifest_hash: Option<String>,
    pub helpful_count: u32,
    pub harmful_count: u32,
    pub state: BulletState,
    pub valid_from: i64,
    pub valid_until: Option<i64>,
    pub last_used_at: i64,
}

impl AceBullet {
    pub fn net_score(&self) -> i64 {
        self.helpful_count as i64 - self.harmful_count as i64
    }

    /// True if currently valid at `now_ms` (not bitemporally invalidated and not TTL-expired).
    pub fn is_valid_at(&self, now_ms: i64) -> bool {
        if let Some(until) = self.valid_until
            && now_ms >= until
        {
            return false;
        }
        if self.kind == MemoryKind::AntiPattern
            && now_ms.saturating_sub(self.last_used_at) > ANTI_PATTERN_TTL_MS
        {
            return false;
        }
        true
    }
}

/// Incremental delta operation emitted by a Reflector or deterministic verifier sensor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoryDelta {
    Add {
        kind: MemoryKind,
        scope_glob: String,
        rule_text: String,
        evidence_turn_id: Option<i64>,
        auto_activate: bool,
    },
    BumpHelpful {
        id: String,
    },
    BumpHarmful {
        id: String,
    },
    Invalidate {
        id: String,
    },
}

/// Compute a deterministic 12-char hex fingerprint of the repository's root manifests.
/// Used to bitemporally invalidate stale commands or anti-patterns when dependencies change.
pub fn compute_manifest_hash(root: &Path) -> Option<String> {
    let mut hasher = Sha256::new();
    let mut found_any = false;
    for name in MANIFEST_FILES {
        let path = root.join(name);
        if let Ok(bytes) = std::fs::read(&path) {
            found_any = true;
            hasher.update(name.as_bytes());
            hasher.update([0u8]);
            hasher.update(&bytes);
            hasher.update([0u8]);
        }
    }
    found_any.then(|| hex::encode(hasher.finalize())[..12].to_string())
}

/// Compute a deterministic bullet ID from `(project_root, kind, scope_glob, normalized rule)`.
pub fn bullet_id(project_root: &str, kind: MemoryKind, scope_glob: &str, rule_text: &str) -> String {
    let normalized = rule_text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();
    let mut hasher = Sha256::new();
    hasher.update(project_root.as_bytes());
    hasher.update([0u8]);
    hasher.update(kind.as_str().as_bytes());
    hasher.update([0u8]);
    hasher.update(scope_glob.trim().as_bytes());
    hasher.update([0u8]);
    hasher.update(normalized.as_bytes());
    format!("ace-{}", &hex::encode(hasher.finalize())[..12])
}

/// Deterministic ACE Curator: applies incremental delta patches, deduplicates by ID,
/// enforces harmful>helpful deprecation, manifest invalidation, and anti-pattern TTL decay.
pub fn curate_deltas(
    project_root: &str,
    existing: &[AceBullet],
    deltas: &[MemoryDelta],
    current_manifest_hash: Option<&str>,
    now_ms: i64,
) -> Vec<AceBullet> {
    let mut bullets: Vec<AceBullet> = existing.to_vec();

    // 1. Bitemporally invalidate stale manifest-bound or TTL-expired anti-pattern bullets.
    for b in &mut bullets {
        if b.valid_until.is_some() {
            continue;
        }
        let manifest_stale = match (b.manifest_hash.as_deref(), current_manifest_hash) {
            (Some(old), Some(cur)) => old != cur,
            _ => false,
        };
        let ttl_expired = b.kind == MemoryKind::AntiPattern
            && now_ms.saturating_sub(b.last_used_at) > ANTI_PATTERN_TTL_MS;
        if manifest_stale || ttl_expired {
            b.valid_until = Some(now_ms);
            b.state = BulletState::Deprecated;
        }
    }

    // 2. Apply incremental delta ops (never monolithic rewrites).
    for delta in deltas {
        match delta {
            MemoryDelta::Add {
                kind,
                scope_glob,
                rule_text,
                evidence_turn_id,
                auto_activate,
            } => {
                let clean = rule_text.trim();
                if clean.is_empty() {
                    continue;
                }
                let scope = scope_glob.trim().to_string();
                let id = bullet_id(project_root, *kind, &scope, clean);
                if let Some(slot) = bullets.iter_mut().find(|b| b.id == id) {
                    slot.helpful_count = slot.helpful_count.saturating_add(1);
                    slot.last_used_at = now_ms;
                    slot.valid_until = None;
                    slot.manifest_hash = current_manifest_hash.map(str::to_string);
                    if (*auto_activate || slot.helpful_count >= 2) && slot.harmful_count == 0 {
                        slot.state = BulletState::Active;
                    }
                } else {
                    let state = if *auto_activate && *kind == MemoryKind::Command {
                        BulletState::Active
                    } else {
                        BulletState::Staged
                    };
                    bullets.push(AceBullet {
                        id,
                        project_root: project_root.to_string(),
                        kind: *kind,
                        scope_glob: scope,
                        rule_text: clean.to_string(),
                        evidence_turn_id: *evidence_turn_id,
                        manifest_hash: current_manifest_hash.map(str::to_string),
                        helpful_count: 1,
                        harmful_count: 0,
                        state,
                        valid_from: now_ms,
                        valid_until: None,
                        last_used_at: now_ms,
                    });
                }
            }
            MemoryDelta::BumpHelpful { id } => {
                if let Some(slot) = bullets.iter_mut().find(|b| b.id == *id) {
                    slot.helpful_count = slot.helpful_count.saturating_add(1);
                    slot.last_used_at = now_ms;
                    if slot.state == BulletState::Staged
                        && slot.helpful_count >= 2
                        && slot.harmful_count == 0
                    {
                        slot.state = BulletState::Active;
                    }
                }
            }
            MemoryDelta::BumpHarmful { id } => {
                if let Some(slot) = bullets.iter_mut().find(|b| b.id == *id) {
                    slot.harmful_count = slot.harmful_count.saturating_add(1);
                    if slot.harmful_count > slot.helpful_count {
                        slot.state = BulletState::Deprecated;
                        slot.valid_until = Some(now_ms);
                    }
                }
            }
            MemoryDelta::Invalidate { id } => {
                if let Some(slot) = bullets.iter_mut().find(|b| b.id == *id) {
                    slot.state = BulletState::Deprecated;
                    slot.valid_until = Some(now_ms);
                }
            }
        }
    }

    bullets
}

/// Compile a deterministic, prompt-cache-safe Tier-1 Repo Snapshot (<=1,200 tokens)
/// from active repo-wide ACE bullets and optional learned policy hints.
/// Contains ZERO timestamps, counters, or volatile text so Turn-1 KV-cache prefix
/// stays stable across sessions.
pub fn compile_tier1_snapshot(
    bullets: &[AceBullet],
    policy: Option<&ProjectPolicy>,
    now_ms: i64,
) -> Option<String> {
    let mut active: Vec<&AceBullet> = bullets
        .iter()
        .filter(|b| {
            b.state == BulletState::Active
                && b.scope_glob.is_empty()
                && b.is_valid_at(now_ms)
                && b.net_score() >= 0
        })
        .collect();

    // Deterministic sort: kind priority -> net_score DESC -> id ASC.
    active.sort_by(|a, b| {
        a.kind
            .priority()
            .cmp(&b.kind.priority())
            .then_with(|| b.net_score().cmp(&a.net_score()))
            .then_with(|| a.id.cmp(&b.id))
    });

    let mut lines: Vec<String> = Vec::new();
    let header = "Project playbook (compiled snapshot):";
    lines.push(header.to_string());
    let mut bytes = header.len() + 1;

    if let Some(pol) = policy {
        let hint = format!("- Navigation: {}", pol.discovery_mode.guidance_hint());
        if bytes + hint.len() + 1 <= MAX_TIER1_SNAPSHOT_BYTES {
            bytes += hint.len() + 1;
            lines.push(hint);
        }
    }

    let mut current_kind: Option<MemoryKind> = None;
    let mut added_bullet = false;
    for b in active {
        if current_kind != Some(b.kind) {
            let section = format!("{}:", b.kind.section_label());
            if bytes + section.len() + 1 > MAX_TIER1_SNAPSHOT_BYTES {
                break;
            }
            bytes += section.len() + 1;
            lines.push(section);
            current_kind = Some(b.kind);
        }
        let line = format!("- {}", b.rule_text);
        if bytes + line.len() + 1 > MAX_TIER1_SNAPSHOT_BYTES {
            break;
        }
        bytes += line.len() + 1;
        lines.push(line);
        added_bullet = true;
    }

    if !added_bullet && policy.is_none() {
        return None;
    }
    if lines.len() <= 1 {
        return None;
    }
    Some(lines.join("\n"))
}

/// Return active Tier-3 path-triggered rules whose `scope_glob` matches any of
/// `touched_paths` (prefix or simple `*` wildcard match), loaded lazily on demand.
pub fn matching_tier3_rules<'a>(
    bullets: &'a [AceBullet],
    touched_paths: &[String],
    now_ms: i64,
) -> Vec<&'a AceBullet> {
    if touched_paths.is_empty() {
        return Vec::new();
    }
    let mut matched: Vec<&AceBullet> = bullets
        .iter()
        .filter(|b| {
            b.state == BulletState::Active
                && !b.scope_glob.is_empty()
                && b.is_valid_at(now_ms)
                && touched_paths
                    .iter()
                    .any(|p| simple_glob_match(&b.scope_glob, p))
        })
        .collect();
    matched.sort_by(|a, b| b.net_score().cmp(&a.net_score()).then_with(|| a.id.cmp(&b.id)));
    matched
}

fn simple_glob_match(pattern: &str, path: &str) -> bool {
    let pat = pattern.trim().replace('\\', "/");
    let target = path.replace('\\', "/");
    if pat.is_empty() {
        return false;
    }
    if let Some((prefix, suffix)) = pat.split_once('*') {
        return target.starts_with(prefix)
            && target.ends_with(suffix)
            && target.len() >= prefix.len() + suffix.len();
    }
    target.starts_with(&pat) || target.contains(&pat)
}

/// Append matched Tier-3 path-triggered rules to a prompt (e.g. `/review`) without
/// mutating the frozen Tier-0/1/2 prefix cache.
pub fn append_tier3_rules(mut prompt: String, rules: &[&AceBullet]) -> String {
    if rules.is_empty() {
        return prompt;
    }
    prompt.push_str("\n\nPath-scoped project rules:");
    for rule in rules.iter().take(6) {
        prompt.push_str(&format!("\n- [{}] {}", rule.scope_glob, rule.rule_text));
    }
    prompt
}

/// Maximum number of newly staged bullets per repo per 24-hour window from the
/// idle sleep-time reflector so high-signal turns never spam the playbook.
pub const MAX_STAGED_PER_DAY: usize = 8;

/// Idle sleep-time reflector pass (0 ms foreground latency): inspects high-signal
/// turns (tool loops, repeated denials, oversized outputs/edits, or negative outcomes)
/// and stages atomic `Convention` / `AntiPattern` ACE deltas within a daily cap.
/// Returns the number of deltas applied.
pub fn reflect_high_signal_turn(
    store: &crate::store::Store,
    root: &Path,
    metrics: &crate::trace_learning::TurnMetrics,
    outcome_score: f64,
    now_ms: i64,
) -> usize {
    let project_root = root.to_string_lossy().into_owned();
    if project_root.trim().is_empty() {
        return 0;
    }

    let mut deltas = Vec::new();
    if let Some((ref tag, count)) = metrics.repeated_tag
        && crate::trace_learning::is_loop_guard_tag(tag)
        && count >= 5
    {
        deltas.push(MemoryDelta::Add {
            kind: MemoryKind::AntiPattern,
            scope_glob: String::new(),
            rule_text: format!(
                "Batch `{tag}` passes instead of repeating sequential `{tag}` calls ({count}x loop observed)."
            ),
            evidence_turn_id: None,
            auto_activate: false,
        });
    }
    if metrics.oversized_run_tokens >= 2_500 {
        deltas.push(MemoryDelta::Add {
            kind: MemoryKind::Convention,
            scope_glob: String::new(),
            rule_text: "Prefer targeted test/check filters over verbose full-suite logs."
                .to_string(),
            evidence_turn_id: None,
            auto_activate: false,
        });
    }
    if metrics.oversized_edit_tokens >= 2_500 {
        deltas.push(MemoryDelta::Add {
            kind: MemoryKind::Convention,
            scope_glob: String::new(),
            rule_text: "Keep edits surgical using `ast_slice` context rather than rewriting large files."
                .to_string(),
            evidence_turn_id: None,
            auto_activate: false,
        });
    }
    if outcome_score <= -0.4 && metrics.denied >= 2 {
        deltas.push(MemoryDelta::Add {
            kind: MemoryKind::AntiPattern,
            scope_glob: String::new(),
            rule_text: "Check tool permissions or use read-only indexed tools before retrying denied commands."
                .to_string(),
            evidence_turn_id: None,
            auto_activate: false,
        });
    }

    if deltas.is_empty() {
        return 0;
    }

    let existing = store.load_ace_bullets(&project_root).unwrap_or_default();
    let day_cutoff = now_ms.saturating_sub(86_400_000);
    let recent_staged = existing
        .iter()
        .filter(|b| b.state == BulletState::Staged && b.valid_from >= day_cutoff)
        .count();
    let remaining_budget = MAX_STAGED_PER_DAY.saturating_sub(recent_staged);
    if remaining_budget == 0 {
        return 0;
    }
    deltas.truncate(remaining_budget);

    let manifest_hash = compute_manifest_hash(root);
    let applied = deltas.len();
    let updated = curate_deltas(
        &project_root,
        &existing,
        &deltas,
        manifest_hash.as_deref(),
        now_ms,
    );
    for bullet in &updated {
        let _ = store.upsert_ace_bullet(bullet);
    }
    applied
}

/// Idle/post-verifier sleep-time hook: record a deterministic `shadow_verifier`
/// outcome into the project's bitemporal ACE bullet store and invalidate any
/// stale manifest-bound bullets.
pub fn record_verifier_observation(
    store: &crate::store::Store,
    root: &Path,
    check_name: &str,
    passed: bool,
    now_ms: i64,
) {
    let project_root = root.to_string_lossy().into_owned();
    if project_root.trim().is_empty() || check_name.trim().is_empty() {
        return;
    }
    let manifest_hash = compute_manifest_hash(root);
    let existing = store.load_ace_bullets(&project_root).unwrap_or_default();
    let rule = format!("Fastest verified check: `{check_name}`");
    let deltas = if passed {
        vec![MemoryDelta::Add {
            kind: MemoryKind::Command,
            scope_glob: String::new(),
            rule_text: rule,
            evidence_turn_id: None,
            auto_activate: true,
        }]
    } else {
        // Don't permanently blacklist a check on one compile failure; only refresh invalidation pass.
        Vec::new()
    };
    let updated = curate_deltas(
        &project_root,
        &existing,
        &deltas,
        manifest_hash.as_deref(),
        now_ms,
    );
    for bullet in &updated {
        let _ = store.upsert_ace_bullet(bullet);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn curator_deduplicates_promotes_and_invalidates_on_manifest_change() {
        let root = "/tmp/repo-ace";
        let d1 = vec![
            MemoryDelta::Add {
                kind: MemoryKind::Command,
                scope_glob: String::new(),
                rule_text: "Fastest verified check: `cargo check --offline --quiet`".into(),
                evidence_turn_id: Some(1),
                auto_activate: true,
            },
            MemoryDelta::Add {
                kind: MemoryKind::Convention,
                scope_glob: String::new(),
                rule_text: "Use `Store::open_in` in unit tests instead of touching user home.".into(),
                evidence_turn_id: Some(1),
                auto_activate: false,
            },
        ];
        let bullets = curate_deltas(root, &[], &d1, Some("hash-v1"), 1_000);
        assert_eq!(bullets.len(), 2);
        let cmd = bullets.iter().find(|b| b.kind == MemoryKind::Command).unwrap();
        let conv = bullets.iter().find(|b| b.kind == MemoryKind::Convention).unwrap();
        assert_eq!(cmd.state, BulletState::Active);
        assert_eq!(conv.state, BulletState::Staged);

        // Second helpful confirmation promotes the convention to Active.
        let bullets = curate_deltas(
            root,
            &bullets,
            &[MemoryDelta::BumpHelpful {
                id: conv.id.clone(),
            }],
            Some("hash-v1"),
            2_000,
        );
        let conv2 = bullets.iter().find(|b| b.kind == MemoryKind::Convention).unwrap();
        assert_eq!(conv2.state, BulletState::Active);
        assert_eq!(conv2.helpful_count, 2);

        // Manifest change bitemporally invalidates old bullets.
        let bullets = curate_deltas(root, &bullets, &[], Some("hash-v2"), 3_000);
        assert!(bullets.iter().all(|b| b.state == BulletState::Deprecated));
        assert!(bullets.iter().all(|b| b.valid_until == Some(3_000)));
    }

    #[test]
    fn anti_pattern_decays_after_ttl_to_prevent_false_negative_lockin() {
        let root = "/tmp/repo-ttl";
        let bullets = curate_deltas(
            root,
            &[],
            &[MemoryDelta::Add {
                kind: MemoryKind::AntiPattern,
                scope_glob: String::new(),
                rule_text: "Avoid --all-targets when offline".into(),
                evidence_turn_id: None,
                auto_activate: false,
            }],
            None,
            1_000,
        );
        assert!(bullets[0].is_valid_at(1_000 + ANTI_PATTERN_TTL_MS - 1));
        assert!(!bullets[0].is_valid_at(1_000 + ANTI_PATTERN_TTL_MS + 1));

        let decayed = curate_deltas(root, &bullets, &[], None, 1_000 + ANTI_PATTERN_TTL_MS + 1);
        assert_eq!(decayed[0].state, BulletState::Deprecated);
        assert!(decayed[0].valid_until.is_some());
    }

    #[test]
    fn tier1_snapshot_is_deterministic_capped_and_tier3_matches_globs() {
        let root = "/tmp/repo-snap";
        let mut bullets = Vec::new();
        for i in 0..80 {
            bullets.push(AceBullet {
                id: format!("ace-{i:04}"),
                project_root: root.into(),
                kind: MemoryKind::Convention,
                scope_glob: String::new(),
                rule_text: format!("Convention rule #{i}: keep modules small and deterministic."),
                evidence_turn_id: None,
                manifest_hash: None,
                helpful_count: 3,
                harmful_count: 0,
                state: BulletState::Active,
                valid_from: 1_000,
                valid_until: None,
                last_used_at: 1_000,
            });
        }
        bullets.push(AceBullet {
            id: "ace-scoped".into(),
            project_root: root.into(),
            kind: MemoryKind::SkillTrigger,
            scope_glob: "migrations/*.sql".into(),
            rule_text: "Never edit already-released SQL migrations.".into(),
            evidence_turn_id: None,
            manifest_hash: None,
            helpful_count: 4,
            harmful_count: 0,
            state: BulletState::Active,
            valid_from: 1_000,
            valid_until: None,
            last_used_at: 1_000,
        });

        let snap_a = compile_tier1_snapshot(&bullets, Some(&ProjectPolicy::default()), 2_000)
            .expect("snapshot should compile");
        let snap_b = compile_tier1_snapshot(&bullets, Some(&ProjectPolicy::default()), 9_000)
            .expect("snapshot should compile");
        assert_eq!(snap_a, snap_b, "Tier-1 snapshot must be byte-identical for KV cache hits");
        assert!(
            snap_a.len() <= MAX_TIER1_SNAPSHOT_BYTES,
            "Tier-1 snapshot must obey <=1,200-token cap"
        );
        assert!(
            !snap_a.contains("Never edit already-released SQL migrations"),
            "Tier-3 scoped rules must not leak into Tier-1 snapshot"
        );

        let matched = matching_tier3_rules(
            &bullets,
            &["migrations/20261226_test.sql".to_string()],
            2_000,
        );
        assert_eq!(matched.len(), 1);
        assert_eq!(matched[0].id, "ace-scoped");

        let enriched = append_tier3_rules("Base review prompt".into(), &matched);
        assert!(enriched.contains("Path-scoped project rules:"));
        assert!(enriched.contains("[migrations/*.sql] Never edit already-released SQL migrations."));
    }
}
