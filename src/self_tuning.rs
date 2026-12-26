//! Per-project adaptive control plane (Tier-1 autonomy).
//!
//! Moves Chat's hardcoded handoff, spill-firewall, discovery, and fast-model
//! routing constants into a versioned [`ProjectPolicy`] per repository.
//! Uses Hierarchical Empirical-Bayes Thompson Sampling (anonymous numeric
//! global priors + discounted per-repo counts) paired with a 1-parameter
//! primal–dual token-cost pacer and an immutable Pareto/circuit-breaker gate
//! that promotes improvements and instantly rolls back regressions.

use crate::store::PolicyPerformance;
use rand::Rng;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

/// Geometric forgetting factor for per-repo bandit counts (adapts within ~15–30 turns).
pub const BANDIT_DISCOUNT_GAMMA: f64 = 0.96;
/// Minimum turns before a canary policy can be promoted.
pub const MIN_CANARY_TURNS: u64 = 5;
/// Minimum turns before the emergency circuit-breaker can roll back a bad canary.
pub const MIN_CIRCUIT_BREAKER_TURNS: u64 = 3;
/// Target uncached input tokens per turn for the primal–dual cost pacer.
pub const TARGET_UNCACHED_INPUT_TOKENS: f64 = 6_000.0;

/// Discovery strategy arm tuned per repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DiscoveryMode {
    /// Prefer `get_machine_ir` + batched `ast_slice` before raw file reads.
    #[default]
    IndexedFirst,
    /// Mix indexed search and direct reads depending on file size.
    Balanced,
    /// Prefer direct file reads (ideal for tiny repos / scripts).
    DirectFirst,
}

impl DiscoveryMode {
    pub const ALL: [Self; 3] = [Self::IndexedFirst, Self::Balanced, Self::DirectFirst];

    pub const fn arm_key(self) -> &'static str {
        match self {
            Self::IndexedFirst => "discovery:indexed_first",
            Self::Balanced => "discovery:balanced",
            Self::DirectFirst => "discovery:direct_first",
        }
    }

    pub const fn guidance_hint(self) -> &'static str {
        match self {
            Self::IndexedFirst => {
                "Prefer `get_machine_ir` / `query_codebase` + batched `ast_slice` before raw full-file reads."
            }
            Self::Balanced => {
                "Use `query_codebase` for cross-file lookup and direct reads for small local files."
            }
            Self::DirectFirst => {
                "Small repo profile: read target files directly rather than running heavy index traversals."
            }
        }
    }
}

/// Handoff aggressiveness profile arm tuned per repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HandoffProfile {
    /// Earlier handoff for complex cross-file repos.
    Aggressive,
    /// Balanced defaults matching Chat's original constants.
    #[default]
    Balanced,
    /// Relaxed watermarks for simple repos with long stable threads.
    Relaxed,
}

impl HandoffProfile {
    pub const ALL: [Self; 3] = [Self::Aggressive, Self::Balanced, Self::Relaxed];

    pub const fn arm_key(self) -> &'static str {
        match self {
            Self::Aggressive => "handoff:aggressive",
            Self::Balanced => "handoff:balanced",
            Self::Relaxed => "handoff:relaxed",
        }
    }
}

/// Spill-firewall cap profile arm tuned per repository.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SpillProfile {
    /// 4 KiB (~1k tokens) — tightest uncached token budget.
    Compact,
    /// 8 KiB (~2k tokens) — default.
    #[default]
    Standard,
    /// 16 KiB (~4k tokens) — reduces `read_spill` follow-up retries on verbose test logs.
    Generous,
}

impl SpillProfile {
    pub const ALL: [Self; 3] = [Self::Compact, Self::Standard, Self::Generous];

    pub const fn arm_key(self) -> &'static str {
        match self {
            Self::Compact => "spill:compact",
            Self::Standard => "spill:standard",
            Self::Generous => "spill:generous",
        }
    }

    pub const fn threshold_bytes(self) -> usize {
        match self {
            Self::Compact => 4_096,
            Self::Standard => 8_192,
            Self::Generous => 16_384,
        }
    }
}

/// Versioned, strictly bounded per-project tuning knobs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectPolicy {
    pub heavy_turn_min_depth: usize,
    pub heavy_turn_tokens: u64,
    pub long_turn_ms: u64,
    pub long_turn_tokens: u64,
    pub deep_thread_turns: usize,
    pub deep_thread_turn_tokens: u64,
    pub spill_threshold_bytes: usize,
    pub discovery_mode: DiscoveryMode,
    pub handoff_profile: HandoffProfile,
    pub spill_profile: SpillProfile,
    pub fast_model_scout: bool,
    pub fast_model_review: bool,
    #[serde(default)]
    pub preferred_verifier_cmd: Option<String>,
    #[serde(default)]
    pub manifest_hash: Option<String>,
}

impl Default for ProjectPolicy {
    fn default() -> Self {
        Self {
            heavy_turn_min_depth: crate::trace_learning::HEAVY_TURN_MIN_DEPTH,
            heavy_turn_tokens: crate::trace_learning::HEAVY_TURN_TOKENS,
            long_turn_ms: crate::trace_learning::LONG_TURN_MS,
            long_turn_tokens: crate::trace_learning::LONG_TURN_TOKENS,
            deep_thread_turns: crate::trace_learning::DEEP_THREAD_TURNS,
            deep_thread_turn_tokens: crate::trace_learning::DEEP_THREAD_TURN_TOKENS,
            spill_threshold_bytes: crate::spill_firewall::SPILL_THRESHOLD_BYTES,
            discovery_mode: DiscoveryMode::IndexedFirst,
            handoff_profile: HandoffProfile::Balanced,
            spill_profile: SpillProfile::Standard,
            fast_model_scout: true,
            fast_model_review: true,
            preferred_verifier_cmd: None,
            manifest_hash: None,
        }
    }
}

impl ProjectPolicy {
    /// Enforce hard safety bounds on every numeric knob so self-tuning can never
    /// drift into pathological thresholds.
    pub fn clamp_to_bounds(&mut self) {
        self.heavy_turn_min_depth = self.heavy_turn_min_depth.clamp(6, 20);
        self.heavy_turn_tokens = self.heavy_turn_tokens.clamp(500_000, 2_000_000);
        self.long_turn_ms = self.long_turn_ms.clamp(90_000, 360_000);
        self.long_turn_tokens = self.long_turn_tokens.clamp(250_000, 1_000_000);
        self.deep_thread_turns = self.deep_thread_turns.clamp(15, 50);
        self.deep_thread_turn_tokens = self.deep_thread_turn_tokens.clamp(250_000, 1_000_000);
        self.spill_threshold_bytes = self.spill_threshold_bytes.clamp(4_096, 24_576);
    }

    /// Apply a discrete `HandoffProfile` to the numeric handoff thresholds.
    pub fn apply_handoff_profile(&mut self, profile: HandoffProfile) {
        self.handoff_profile = profile;
        match profile {
            HandoffProfile::Aggressive => {
                self.heavy_turn_min_depth = 8;
                self.heavy_turn_tokens = 750_000;
                self.long_turn_ms = 140_000;
                self.long_turn_tokens = 400_000;
                self.deep_thread_turns = 22;
                self.deep_thread_turn_tokens = 400_000;
            }
            HandoffProfile::Balanced => {
                self.heavy_turn_min_depth = crate::trace_learning::HEAVY_TURN_MIN_DEPTH;
                self.heavy_turn_tokens = crate::trace_learning::HEAVY_TURN_TOKENS;
                self.long_turn_ms = crate::trace_learning::LONG_TURN_MS;
                self.long_turn_tokens = crate::trace_learning::LONG_TURN_TOKENS;
                self.deep_thread_turns = crate::trace_learning::DEEP_THREAD_TURNS;
                self.deep_thread_turn_tokens = crate::trace_learning::DEEP_THREAD_TURN_TOKENS;
            }
            HandoffProfile::Relaxed => {
                self.heavy_turn_min_depth = 14;
                self.heavy_turn_tokens = 1_400_000;
                self.long_turn_ms = 240_000;
                self.long_turn_tokens = 700_000;
                self.deep_thread_turns = 40;
                self.deep_thread_turn_tokens = 700_000;
            }
        }
        self.clamp_to_bounds();
    }

    /// Apply a discrete `SpillProfile` to the spill threshold.
    pub fn apply_spill_profile(&mut self, profile: SpillProfile) {
        self.spill_profile = profile;
        self.spill_threshold_bytes = profile.threshold_bytes();
        self.clamp_to_bounds();
    }

    /// Deterministic short hash uniquely identifying this policy configuration.
    pub fn policy_hash(&self) -> String {
        let canonical = serde_json::to_string(self).unwrap_or_default();
        let digest = Sha256::digest(canonical.as_bytes());
        format!("pol-{}", &hex::encode(digest)[..12])
    }
}

/// Anonymous numeric prior shared across repositories (never stores text).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalArmPrior {
    pub alpha: f64,
    pub beta: f64,
    pub cost_sum: f64,
    pub cost_count: u64,
}

impl Default for GlobalArmPrior {
    fn default() -> Self {
        Self {
            alpha: 2.0,
            beta: 1.0,
            cost_sum: TARGET_UNCACHED_INPUT_TOKENS,
            cost_count: 1,
        }
    }
}

/// Discounted per-repository arm statistics.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ArmStats {
    pub alpha: f64,
    pub beta: f64,
    pub discounted_cost_sum: f64,
    pub discounted_count: f64,
}

impl ArmStats {
    pub fn observe(&mut self, reward_01: f64, uncached_tokens: f64) {
        let r = reward_01.clamp(0.0, 1.0);
        self.alpha = self.alpha * BANDIT_DISCOUNT_GAMMA + r;
        self.beta = self.beta * BANDIT_DISCOUNT_GAMMA + (1.0 - r);
        self.discounted_cost_sum =
            self.discounted_cost_sum * BANDIT_DISCOUNT_GAMMA + uncached_tokens.max(0.0);
        self.discounted_count = self.discounted_count * BANDIT_DISCOUNT_GAMMA + 1.0;
    }

    pub fn mean_cost(&self, prior: &GlobalArmPrior) -> f64 {
        let prior_mean = if prior.cost_count > 0 {
            prior.cost_sum / prior.cost_count as f64
        } else {
            TARGET_UNCACHED_INPUT_TOKENS
        };
        let total_weight = self.discounted_count + 2.0;
        (self.discounted_cost_sum + 2.0 * prior_mean) / total_weight
    }
}

/// Per-project bandit state + primal–dual cost pacer.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BanditState {
    pub arms: HashMap<String, ArmStats>,
    /// Primal–dual shadow price for uncached input tokens (`0.0..=2.0`).
    pub lambda: f64,
    pub observations: u64,
}

impl Default for BanditState {
    fn default() -> Self {
        Self {
            arms: HashMap::new(),
            lambda: 0.25,
            observations: 0,
        }
    }
}

impl BanditState {
    /// Record one completed turn's grounded outcome and uncached token cost
    /// against the active policy's arms, and update the primal–dual pacer `lambda`.
    pub fn observe_turn(&mut self, policy: &ProjectPolicy, outcome_score: f64, uncached_tokens: f64) {
        let reward_01 = ((outcome_score + 1.0) * 0.5).clamp(0.0, 1.0);
        for key in [
            policy.discovery_mode.arm_key(),
            policy.handoff_profile.arm_key(),
            policy.spill_profile.arm_key(),
        ] {
            self.arms
                .entry(key.to_string())
                .or_default()
                .observe(reward_01, uncached_tokens);
        }
        // Primal–dual step: raise cost pressure when uncached tokens exceed target.
        let step = 0.05;
        let violation = (uncached_tokens - TARGET_UNCACHED_INPUT_TOKENS)
            / TARGET_UNCACHED_INPUT_TOKENS;
        self.lambda = (self.lambda + step * violation).clamp(0.0, 2.0);
        self.observations = self.observations.saturating_add(1);
    }

    /// Select the highest-scoring arm from `arm_keys` using Hierarchical Empirical-Bayes
    /// Thompson Sampling minus the primal–dual normalized token-cost penalty.
    pub fn select_arm<'a>(
        &self,
        arm_keys: &[&'a str],
        priors: &HashMap<String, GlobalArmPrior>,
        rng: &mut impl Rng,
    ) -> &'a str {
        let mut best_key = arm_keys[0];
        let mut best_score = f64::NEG_INFINITY;
        for &key in arm_keys {
            let prior = priors.get(key).copied().unwrap_or_default();
            let local = self.arms.get(key).copied().unwrap_or_default();
            let post_alpha = (prior.alpha + local.alpha).max(0.5);
            let post_beta = (prior.beta + local.beta).max(0.5);
            let sampled_quality = sample_beta(post_alpha, post_beta, rng);
            let expected_cost = local.mean_cost(&prior) / TARGET_UNCACHED_INPUT_TOKENS;
            let utility = sampled_quality - self.lambda * 0.15 * expected_cost;
            if utility > best_score {
                best_score = utility;
                best_key = key;
            }
        }
        best_key
    }

    /// Propose a bounded candidate policy from the current posterior.
    pub fn propose_candidate(
        &self,
        current: &ProjectPolicy,
        priors: &HashMap<String, GlobalArmPrior>,
        rng: &mut impl Rng,
    ) -> ProjectPolicy {
        let mut next = current.clone();
        let d_keys: Vec<&str> = DiscoveryMode::ALL.iter().map(|m| m.arm_key()).collect();
        let chosen_d = self.select_arm(&d_keys, priors, rng);
        next.discovery_mode = DiscoveryMode::ALL
            .into_iter()
            .find(|m| m.arm_key() == chosen_d)
            .unwrap_or(current.discovery_mode);

        let h_keys: Vec<&str> = HandoffProfile::ALL.iter().map(|m| m.arm_key()).collect();
        let chosen_h = self.select_arm(&h_keys, priors, rng);
        let h_prof = HandoffProfile::ALL
            .into_iter()
            .find(|m| m.arm_key() == chosen_h)
            .unwrap_or(current.handoff_profile);
        next.apply_handoff_profile(h_prof);

        let s_keys: Vec<&str> = SpillProfile::ALL.iter().map(|m| m.arm_key()).collect();
        let chosen_s = self.select_arm(&s_keys, priors, rng);
        let s_prof = SpillProfile::ALL
            .into_iter()
            .find(|m| m.arm_key() == chosen_s)
            .unwrap_or(current.spill_profile);
        next.apply_spill_profile(s_prof);

        next.clamp_to_bounds();
        next
    }
}

/// Persisted per-project policy state (active, parent for rollback, canary flag, bandit state).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ProjectPolicyState {
    pub project_root: String,
    pub active_version: String,
    pub parent_version: Option<String>,
    pub active_policy: ProjectPolicy,
    pub parent_policy: Option<ProjectPolicy>,
    pub canary_active: bool,
    pub canary_started_at: Option<i64>,
    pub bandit: BanditState,
    pub rollbacks: u32,
    pub updated_at: i64,
}

impl ProjectPolicyState {
    pub fn new_default(project_root: impl Into<String>, now_ms: i64) -> Self {
        let policy = ProjectPolicy::default();
        let version = policy.policy_hash();
        Self {
            project_root: project_root.into(),
            active_version: version,
            parent_version: None,
            active_policy: policy,
            parent_policy: None,
            canary_active: false,
            canary_started_at: None,
            bandit: BanditState::default(),
            rollbacks: 0,
            updated_at: now_ms,
        }
    }

    /// Stage a candidate policy as a canary while keeping the current verified
    /// policy as `parent_policy` for instant rollback.
    pub fn start_canary(&mut self, mut candidate: ProjectPolicy, now_ms: i64) -> bool {
        candidate.clamp_to_bounds();
        let cand_version = candidate.policy_hash();
        if cand_version == self.active_version {
            return false;
        }
        self.parent_version = Some(self.active_version.clone());
        self.parent_policy = Some(self.active_policy.clone());
        self.active_version = cand_version;
        self.active_policy = candidate;
        self.canary_active = true;
        self.canary_started_at = Some(now_ms);
        self.updated_at = now_ms;
        true
    }

    /// Promote the running canary to verified active status.
    pub fn promote_canary(&mut self, now_ms: i64) {
        self.canary_active = false;
        self.canary_started_at = None;
        self.updated_at = now_ms;
    }

    /// Instantly revert to the last verified `parent_policy`.
    pub fn rollback_to_parent(&mut self, now_ms: i64) -> bool {
        let (Some(parent_ver), Some(parent_pol)) =
            (self.parent_version.take(), self.parent_policy.take())
        else {
            self.canary_active = false;
            self.canary_started_at = None;
            self.updated_at = now_ms;
            return false;
        };
        self.active_version = parent_ver;
        self.active_policy = parent_pol;
        self.canary_active = false;
        self.canary_started_at = None;
        self.rollbacks = self.rollbacks.saturating_add(1);
        self.updated_at = now_ms;
        true
    }
}

/// Immutable Pareto + circuit-breaker verdict for a running canary policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CanaryDecision {
    KeepWaiting,
    Promote,
    Rollback(String),
}

/// Evaluate whether a running canary policy should be promoted, rolled back,
/// or continue collecting samples. Never promotes if quality or non-revert rate
/// drops beyond the hard floor (`-0.02`), and trips the circuit breaker early
/// on severe regressions.
pub fn evaluate_canary_gate(
    canary: &PolicyPerformance,
    parent: &PolicyPerformance,
) -> CanaryDecision {
    if canary.turns < MIN_CIRCUIT_BREAKER_TURNS {
        return CanaryDecision::KeepWaiting;
    }

    // Emergency circuit breaker: immediate rollback on sharp quality or revert regression.
    if parent.turns > 0 {
        if canary.avg_outcome_score < parent.avg_outcome_score - 0.15 {
            return CanaryDecision::Rollback(format!(
                "outcome_score dropped from {:.2} to {:.2}",
                parent.avg_outcome_score, canary.avg_outcome_score
            ));
        }
        if canary.non_revert_rate < parent.non_revert_rate - 0.10 {
            return CanaryDecision::Rollback(format!(
                "non_revert_rate dropped from {:.0}% to {:.0}%",
                parent.non_revert_rate * 100.0,
                canary.non_revert_rate * 100.0
            ));
        }
    } else if canary.avg_outcome_score < -0.25 {
        return CanaryDecision::Rollback(format!(
            "canary outcome_score fell below floor ({:.2})",
            canary.avg_outcome_score
        ));
    }

    if canary.turns < MIN_CANARY_TURNS {
        return CanaryDecision::KeepWaiting;
    }

    if parent.turns == 0 {
        return if canary.avg_outcome_score >= 0.0 && canary.non_revert_rate >= 0.75 {
            CanaryDecision::Promote
        } else {
            CanaryDecision::Rollback("canary failed baseline quality floor".to_string())
        };
    }

    // Hard Pareto quality & cache-hit floors.
    if canary.avg_outcome_score < parent.avg_outcome_score - 0.02 {
        return CanaryDecision::Rollback(format!(
            "outcome_score regressed ({:.2} < {:.2})",
            canary.avg_outcome_score, parent.avg_outcome_score
        ));
    }
    if canary.non_revert_rate < parent.non_revert_rate - 0.02 {
        return CanaryDecision::Rollback(format!(
            "non_revert_rate regressed ({:.0}% < {:.0}%)",
            canary.non_revert_rate * 100.0,
            parent.non_revert_rate * 100.0
        ));
    }
    if parent.cache_hit_ratio > 0.2 && canary.cache_hit_ratio < parent.cache_hit_ratio - 0.03 {
        return CanaryDecision::Rollback(format!(
            "cache_hit_ratio regressed ({:.0}% < {:.0}%)",
            canary.cache_hit_ratio * 100.0,
            parent.cache_hit_ratio * 100.0
        ));
    }

    // Require a measurable Pareto improvement on at least one objective.
    let better_outcome = canary.avg_outcome_score >= parent.avg_outcome_score + 0.02;
    let lower_tokens = parent.avg_uncached_input > 0.0
        && canary.avg_uncached_input <= parent.avg_uncached_input * 0.95;
    let better_cache = canary.cache_hit_ratio >= parent.cache_hit_ratio + 0.02;
    if better_outcome || lower_tokens || better_cache {
        CanaryDecision::Promote
    } else {
        CanaryDecision::Rollback("no measurable Pareto gain over parent policy".to_string())
    }
}

/// Observe a completed turn for `project_root`, update per-project bandit counts
/// and anonymous global priors, evaluate any active canary gate (promoting or
/// rolling back automatically), and periodically launch a new bounded canary.
pub fn observe_turn_and_maybe_step(
    store: &crate::store::Store,
    project_root: &str,
    outcome_score: f64,
    uncached_tokens: u64,
    now_ms: i64,
) -> Option<ProjectPolicyState> {
    if project_root.trim().is_empty() {
        return None;
    }
    let mut state = store.load_project_policy(project_root);
    let reward_01 = ((outcome_score + 1.0) * 0.5).clamp(0.0, 1.0);
    state
        .bandit
        .observe_turn(&state.active_policy, outcome_score, uncached_tokens as f64);

    for key in [
        state.active_policy.discovery_mode.arm_key(),
        state.active_policy.handoff_profile.arm_key(),
        state.active_policy.spill_profile.arm_key(),
    ] {
        let _ = store.update_global_prior(key, reward_01, uncached_tokens as f64);
    }

    if state.canary_active {
        let canary_perf = store
            .policy_performance(project_root, &state.active_version)
            .unwrap_or_default();
        let parent_perf = state
            .parent_version
            .as_deref()
            .and_then(|pv| store.policy_performance(project_root, pv).ok())
            .unwrap_or_default();
        match evaluate_canary_gate(&canary_perf, &parent_perf) {
            CanaryDecision::Promote => state.promote_canary(now_ms),
            CanaryDecision::Rollback(_) => {
                state.rollback_to_parent(now_ms);
            }
            CanaryDecision::KeepWaiting => {
                state.updated_at = now_ms;
            }
        }
    } else if state.bandit.observations >= 10 && state.bandit.observations.is_multiple_of(10) {
        let priors = store.load_global_priors();
        let mut rng = rand::rng();
        let candidate = state
            .bandit
            .propose_candidate(&state.active_policy, &priors, &mut rng);
        let _ = state.start_canary(candidate, now_ms);
    } else {
        state.updated_at = now_ms;
    }

    let _ = store.save_project_policy(&state);
    Some(state)
}

/// Sample from `Beta(alpha, beta)` via two Gamma(k, 1) variates (Marsaglia-Tsang).
fn sample_beta(alpha: f64, beta: f64, rng: &mut impl Rng) -> f64 {
    let x = sample_gamma(alpha.max(1e-3), rng);
    let y = sample_gamma(beta.max(1e-3), rng);
    if x + y <= 0.0 {
        0.5
    } else {
        (x / (x + y)).clamp(0.0, 1.0)
    }
}

fn sample_gamma(shape: f64, rng: &mut impl Rng) -> f64 {
    if shape < 1.0 {
        let u: f64 = rng.random_range(1e-9..1.0);
        return sample_gamma(shape + 1.0, rng) * u.powf(1.0 / shape);
    }
    let d = shape - 1.0 / 3.0;
    let c = 1.0 / (9.0 * d).sqrt();
    loop {
        let (x, v) = loop {
            let z = sample_standard_normal(rng);
            let v = 1.0 + c * z;
            if v > 0.0 {
                break (z, v * v * v);
            }
        };
        let u: f64 = rng.random_range(1e-9..1.0);
        if u < 1.0 - 0.0331 * (x * x) * (x * x) {
            return d * v;
        }
        if u.ln() < 0.5 * x * x + d * (1.0 - v + v.ln()) {
            return d * v;
        }
    }
}

fn sample_standard_normal(rng: &mut impl Rng) -> f64 {
    let u1: f64 = rng.random_range(1e-9..1.0);
    let u2: f64 = rng.random_range(0.0..1.0);
    (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rand::SeedableRng;

    #[test]
    fn policy_bounds_and_hash_are_deterministic() {
        let mut p = ProjectPolicy {
            heavy_turn_min_depth: 1,
            heavy_turn_tokens: 99_000_000,
            spill_threshold_bytes: 128,
            ..Default::default()
        };
        p.clamp_to_bounds();
        assert_eq!(p.heavy_turn_min_depth, 6);
        assert_eq!(p.heavy_turn_tokens, 2_000_000);
        assert_eq!(p.spill_threshold_bytes, 4_096);
        assert_eq!(p.policy_hash(), p.policy_hash());
        assert!(p.policy_hash().starts_with("pol-"));
    }

    #[test]
    fn canary_gate_promotes_pareto_gains_and_rolls_back_regressions() {
        let parent = PolicyPerformance {
            turns: 10,
            avg_outcome_score: 0.70,
            non_revert_rate: 0.90,
            verifier_pass_rate: Some(0.90),
            avg_uncached_input: 8_000.0,
            cache_hit_ratio: 0.92,
            avg_duration_ms: 12_000.0,
        };

        // Too few turns: wait.
        let early = PolicyPerformance { turns: 2, ..parent.clone() };
        assert_eq!(evaluate_canary_gate(&early, &parent), CanaryDecision::KeepWaiting);

        // Severe regression at 3 turns trips circuit breaker immediately.
        let broken = PolicyPerformance {
            turns: 3,
            avg_outcome_score: 0.40,
            ..parent.clone()
        };
        assert!(matches!(
            evaluate_canary_gate(&broken, &parent),
            CanaryDecision::Rollback(_)
        ));

        // Lower uncached tokens (-15%) with parity quality & cache hit promotes.
        let better_tokens = PolicyPerformance {
            turns: 5,
            avg_uncached_input: 6_800.0,
            ..parent.clone()
        };
        assert_eq!(
            evaluate_canary_gate(&better_tokens, &parent),
            CanaryDecision::Promote
        );

        // Lower tokens at the expense of cache-hit collapse (-5%) rolls back.
        let cache_broken = PolicyPerformance {
            turns: 5,
            avg_uncached_input: 6_000.0,
            cache_hit_ratio: 0.85,
            ..parent.clone()
        };
        assert!(matches!(
            evaluate_canary_gate(&cache_broken, &parent),
            CanaryDecision::Rollback(_)
        ));
    }

    #[test]
    fn thompson_bandit_adapts_toward_higher_reward_arm() {
        let mut bandit = BanditState::default();
        let mut good_policy = ProjectPolicy::default();
        good_policy.discovery_mode = DiscoveryMode::DirectFirst;
        let mut bad_policy = ProjectPolicy::default();
        bad_policy.discovery_mode = DiscoveryMode::IndexedFirst;

        for _ in 0..20 {
            bandit.observe_turn(&good_policy, 0.95, 3_000.0);
            bandit.observe_turn(&bad_policy, -0.50, 12_000.0);
        }

        let priors = HashMap::new();
        let mut rng = rand::rngs::StdRng::seed_from_u64(42);
        let keys = [
            DiscoveryMode::IndexedFirst.arm_key(),
            DiscoveryMode::DirectFirst.arm_key(),
        ];
        let mut direct_wins = 0;
        for _ in 0..50 {
            if bandit.select_arm(&keys, &priors, &mut rng) == DiscoveryMode::DirectFirst.arm_key() {
                direct_wins += 1;
            }
        }
        assert!(
            direct_wins >= 40,
            "bandit should strongly prefer DirectFirst, got {direct_wins}/50"
        );
    }

    #[test]
    fn canary_rollback_restores_verified_parent_hash() {
        let mut state = ProjectPolicyState::new_default("/repo/a", 1_000);
        let orig_hash = state.active_version.clone();
        let mut cand = state.active_policy.clone();
        cand.apply_handoff_profile(HandoffProfile::Aggressive);
        assert!(state.start_canary(cand, 2_000));
        assert!(state.canary_active);
        assert_ne!(state.active_version, orig_hash);

        assert!(state.rollback_to_parent(3_000));
        assert!(!state.canary_active);
        assert_eq!(state.active_version, orig_hash);
        assert_eq!(state.rollbacks, 1);
    }
}
