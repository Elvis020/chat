//! Self-learning turn analyzer backed by SPANS trace telemetry.
//!
//! After each completed turn, [`record_turn`] extracts actionable lessons from
//! token usage, duration, tool calls, denials, and error stops, merges them
//! into a deduplicated ledger (`self-improvements.json`), and renders a
//! clickable Markdown backlog (`self-improvements.md`) inside the app config
//! directory so the user can open it in a tab and hand items to an agent.
//!
//! [`evaluate_heavy_turn`] detects turns that crossed the "too heavy" budget
//! (e.g. a 1.5M-token turn or a deep thread with high per-turn cache reads) so
//! `Workspace::maybe_auto_handoff` can automatically ask the agent for a
//! handoff note and move into a fresh thread.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// Minimum thread depth before cumulative token/duration budgets trigger
/// auto-handoff. Early turns (e.g. a big turn #1 feature build) have no stale
/// multi-turn history to drop, and most of their total is repeated cache reads.
pub const HEAVY_TURN_MIN_DEPTH: usize = 10;
/// Total turn tokens (including cache reads) that trigger heavy-turn auto-handoff.
pub const HEAVY_TURN_TOKENS: u64 = 1_000_000;
/// Duration threshold (ms) paired with [`LONG_TURN_TOKENS`] for auto-handoff.
pub const LONG_TURN_MS: u64 = 180_000;
pub const LONG_TURN_TOKENS: u64 = 500_000;
/// Thread depth paired with [`DEEP_THREAD_TURN_TOKENS`] for auto-handoff.
pub const DEEP_THREAD_TURNS: usize = 30;
pub const DEEP_THREAD_TURN_TOKENS: u64 = 500_000;

/// Single-turn trace metrics extracted from a completed `TurnRecord` + spans.
#[derive(Clone, Debug, Default)]
pub struct TurnMetrics {
    pub thread_title: String,
    pub turn_number: usize,
    pub model: String,
    pub duration_ms: u64,
    pub tokens_total: u64,
    pub tokens_input: u64,
    pub tokens_output: u64,
    pub cache_read: u64,
    pub cost: f64,
    pub denied: u32,
    pub stop: String,
    pub span_count: usize,
    pub edit_count: u32,
    pub run_count: u32,
    pub oversized_run_tokens: u64,
    pub oversized_edit_tokens: u64,
    pub has_scratch_artifact: bool,
    pub repeated_tag: Option<(String, u32)>,
}

/// Reason a completed turn should auto-handoff to a fresh thread with a note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HandoffTrigger {
    pub reason: String,
    /// True when the turn hit a problem the app cannot resolve on its own.
    pub needs_attention: bool,
    /// Concrete next steps / user attention points to include in the handoff.
    pub action_items: Vec<String>,
}

impl HandoffTrigger {
    /// Format the trigger and action items for injection into a handoff note
    /// or fresh-thread notice.
    pub fn format_guidance(&self) -> String {
        let mut lines = vec![format!("Handoff reason: {}.", self.reason)];
        if self.needs_attention {
            lines.push("Needs user attention: the app could not resolve this automatically.".to_string());
        }
        if !self.action_items.is_empty() {
            lines.push("Suggested next steps:".to_string());
            for item in &self.action_items {
                lines.push(format!("- {item}"));
            }
        }
        if let Some(md) = markdown_path() {
            lines.push(format!(
                "- Review curated SPANS lessons in `{}`.",
                md.display()
            ));
        }
        lines.join("\n")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LessonSeverity {
    High,
    Medium,
    Low,
}

impl LessonSeverity {
    fn rank(self) -> u8 {
        match self {
            Self::High => 0,
            Self::Medium => 1,
            Self::Low => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::High => "HIGH",
            Self::Medium => "MED",
            Self::Low => "LOW",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LessonEntry {
    pub id: String,
    pub severity: LessonSeverity,
    pub category: String,
    pub title: String,
    pub recommendation: String,
    pub app_file: String,
    pub occurrences: u32,
    pub first_seen_at: i64,
    pub last_seen_at: i64,
    pub last_evidence: String,
    #[serde(default)]
    pub done: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct LessonLedger {
    #[serde(default)]
    lessons: Vec<LessonEntry>,
    #[serde(default)]
    turns_analyzed: u64,
    #[serde(default)]
    updated_at: i64,
}

struct CandidateLesson {
    id: &'static str,
    severity: LessonSeverity,
    category: &'static str,
    title: &'static str,
    recommendation: String,
    app_file: &'static str,
    evidence: String,
}

/// Path to the curated Markdown backlog inside the app config directory.
pub fn markdown_path() -> Option<PathBuf> {
    crate::settings::dir().map(|d| d.join("self-improvements.md"))
}

fn ledger_path() -> Option<PathBuf> {
    crate::settings::dir().map(|d| d.join("self-improvements.json"))
}

fn compact_tokens(tokens: u64) -> String {
    if tokens >= 1_000_000 {
        format!("{:.1}M", tokens as f64 / 1_000_000.0)
    } else if tokens >= 1_000 {
        format!("{:.1}k", tokens as f64 / 1_000.0)
    } else {
        tokens.to_string()
    }
}

fn format_duration(ms: u64) -> String {
    if ms < 1_000 {
        format!("{ms}ms")
    } else if ms < 60_000 {
        format!("{:.1}s", ms as f64 / 1_000.0)
    } else {
        let secs = ms / 1_000;
        format!("{}m {}s", secs / 60, secs % 60)
    }
}

/// True for tool tags that indicate potential edit/command thrashing rather
/// than normal read-only exploration (`read`, `srch`, `web`, `think`, `out`).
pub fn is_loop_guard_tag(tag: &str) -> bool {
    matches!(tag, "edit" | "run" | "del" | "move")
}

/// Build [`TurnMetrics`] from a completed `TurnRecord` and its step spans.
pub fn metrics_from_record_and_spans(
    thread_title: &str,
    turn_number: usize,
    rec: &crate::model::TurnRecord,
    spans: &[(String, &'static str, u32, u32, u64)], // (kind, tag, calls, denied, est_tokens)
) -> TurnMetrics {
    let mut edit_count = 0u32;
    let mut run_count = 0u32;
    let mut oversized_run_tokens = 0u64;
    let mut oversized_edit_tokens = 0u64;
    let mut has_scratch_artifact = false;
    let mut tag_counts: HashMap<&'static str, u32> = HashMap::new();

    for (kind, tag, calls, _denied, est_tokens) in spans {
        if *tag == "edit" {
            edit_count = edit_count.saturating_add(*calls);
            oversized_edit_tokens = oversized_edit_tokens.max(*est_tokens);
        } else if *tag == "run" {
            run_count = run_count.saturating_add(*calls);
            oversized_run_tokens = oversized_run_tokens.max(*est_tokens);
        }
        if kind.contains("/scratch/") || kind.contains("\\scratch\\") {
            has_scratch_artifact = true;
        }
        if is_loop_guard_tag(tag) {
            *tag_counts.entry(*tag).or_insert(0) += *calls;
        }
    }

    let repeated_tag = tag_counts
        .into_iter()
        .filter(|(_, count)| *count >= 4)
        .max_by_key(|(_, count)| *count)
        .map(|(tag, count)| (tag.to_string(), count));

    let model = rec
        .models
        .first()
        .map(|(m, _)| m.clone())
        .unwrap_or_else(|| "model".to_string());
    let duration_ms = rec.ended_at.saturating_sub(rec.started_at).max(0) as u64;

    TurnMetrics {
        thread_title: if thread_title.trim().is_empty() {
            "Untitled".to_string()
        } else {
            thread_title.to_string()
        },
        turn_number,
        model,
        duration_ms,
        tokens_total: rec.tokens.total(),
        tokens_input: rec.tokens.input,
        tokens_output: rec.tokens.output,
        cache_read: rec.tokens.cache_read,
        cost: rec.cost,
        denied: rec.denied,
        stop: rec.stop.to_string(),
        span_count: spans.len(),
        edit_count,
        run_count,
        oversized_run_tokens,
        oversized_edit_tokens,
        has_scratch_artifact,
        repeated_tag,
    }
}

/// Decide whether a completed turn is too heavy or hit a problem the app
/// cannot fix automatically, and should auto-handoff with a note.
pub fn evaluate_heavy_turn(m: &TurnMetrics) -> Option<HandoffTrigger> {
    evaluate_heavy_turn_with_policy(m, &crate::self_tuning::ProjectPolicy::default())
}

/// Policy-aware version of [`evaluate_heavy_turn`] using per-project learned
/// handoff watermarks from [`crate::self_tuning::ProjectPolicy`].
pub fn evaluate_heavy_turn_with_policy(
    m: &TurnMetrics,
    policy: &crate::self_tuning::ProjectPolicy,
) -> Option<HandoffTrigger> {
    let mut reasons = Vec::new();
    let mut action_items = Vec::new();
    let mut needs_attention = false;

    if matches!(m.stop.as_str(), "failed" | "refused" | "limit") {
        needs_attention = true;
        reasons.push(format!(
            "turn #{} ended with status `{}` ({} tokens)",
            m.turn_number,
            m.stop,
            compact_tokens(m.tokens_total),
        ));
        let action = match m.stop.as_str() {
            "refused" => "Review why the turn was refused, adjust the prompt or permissions, and retry in this fresh thread.",
            "limit" => "Split the remaining work into smaller steps and continue from the current files on disk.",
            _ => "Inspect the failure error from the previous turn, decide whether to retry or change approach, and confirm next steps.",
        };
        action_items.push(action.to_string());
    }

    if m.denied >= 2 {
        needs_attention = true;
        reasons.push(format!(
            "turn #{} had {} denied tool call(s)",
            m.turn_number, m.denied,
        ));
        action_items.push(
            "Check which tool calls were denied and either approve/adjust permissions in Settings or guide a different approach.".to_string(),
        );
    }

    if let Some((ref tag, count)) = m.repeated_tag
        && is_loop_guard_tag(tag)
        && count >= 6
    {
        needs_attention = true;
        reasons.push(format!(
            "turn #{} appears stuck in a `{tag}` loop ({count}x)",
            m.turn_number,
        ));
        action_items.push(format!(
            "Diagnose why `{tag}` repeated {count}x in one turn before running another pass.",
        ));
        action_items.push(
            "Batch changes together or ask the user to confirm the target behavior.".to_string(),
        );
    }

    if m.turn_number >= policy.heavy_turn_min_depth && m.tokens_total >= policy.heavy_turn_tokens {
        reasons.push(format!(
            "turn #{} used {} tokens (cache read {})",
            m.turn_number,
            compact_tokens(m.tokens_total),
            compact_tokens(m.cache_read),
        ));
        action_items.push(
            "Continue from the current files on disk without re-reading stale history.".to_string(),
        );
        if m.oversized_run_tokens >= 2_000 {
            action_items.push(
                "Run fast, targeted checks first instead of dumping full build logs.".to_string(),
            );
        }
    } else if m.turn_number >= policy.heavy_turn_min_depth
        && m.duration_ms >= policy.long_turn_ms
        && m.tokens_total >= policy.long_turn_tokens
    {
        reasons.push(format!(
            "turn #{} took {} and used {} tokens",
            m.turn_number,
            format_duration(m.duration_ms),
            compact_tokens(m.tokens_total),
        ));
        action_items.push(
            "Break the remaining work into smaller steps and run fast checks before full builds.".to_string(),
        );
    } else if m.turn_number >= policy.deep_thread_turns
        && m.tokens_total >= policy.deep_thread_turn_tokens
    {
        reasons.push(format!(
            "thread reached turn #{} with {} tokens on the last turn",
            m.turn_number,
            compact_tokens(m.tokens_total),
        ));
        action_items.push(
            "Confirm the active goal in this fresh thread so unrelated history stays behind.".to_string(),
        );
    }

    if reasons.is_empty() {
        return None;
    }

    Some(HandoffTrigger {
        reason: reasons.join("; "),
        needs_attention,
        action_items,
    })
}

fn extract_lessons(m: &TurnMetrics) -> Vec<CandidateLesson> {
    let mut out = Vec::new();
    let loc = format!("{} #{} ({})", m.thread_title, m.turn_number, m.model);

    if m.tokens_total >= HEAVY_TURN_TOKENS
        || (m.cache_read >= 500_000 && m.cache_read * 10 >= m.tokens_total.saturating_mul(7))
    {
        out.push(CandidateLesson {
            id: "heavy-context-cache-read",
            severity: LessonSeverity::High,
            category: "Context Budget",
            title: "Auto-handoff earlier when per-turn cache reads spike",
            recommendation: "Lower the effective turn-token handoff trigger or prompt a fresh handoff note whenever cache reads dominate a turn's token total.".to_string(),
            app_file: "src/workspace.rs",
            evidence: format!(
                "{loc}: {} total ({} in, {} out, {} cache read, {} spans)",
                compact_tokens(m.tokens_total),
                compact_tokens(m.tokens_input),
                compact_tokens(m.tokens_output),
                compact_tokens(m.cache_read),
                m.span_count,
            ),
        });
    }

    if m.turn_number >= DEEP_THREAD_TURNS {
        out.push(CandidateLesson {
            id: "deep-thread-drift",
            severity: LessonSeverity::Medium,
            category: "Thread Hygiene",
            title: "Detect long-running threads and suggest fresh handoff with note",
            recommendation: "Prompt or auto-handoff with a note once threads grow past ~30 turns so stale topic history stops inflating every tool round trip.".to_string(),
            app_file: "src/workspace.rs",
            evidence: format!(
                "{loc}: reached turn #{} with {} tokens",
                m.turn_number,
                compact_tokens(m.tokens_total),
            ),
        });
    }

    if m.oversized_run_tokens >= 2_000 {
        out.push(CandidateLesson {
            id: "oversized-tool-output",
            severity: LessonSeverity::Medium,
            category: "Output Firewall",
            title: "Trim or spill verbose passing command output",
            recommendation: "Route passing build/test outputs above ~2k tokens through the spill firewall summary so future turns stop re-reading raw logs.".to_string(),
            app_file: "src/spill_firewall.rs",
            evidence: format!(
                "{loc}: largest `run` span was ~{} tokens ({} run calls)",
                compact_tokens(m.oversized_run_tokens),
                m.run_count,
            ),
        });
    }

    if m.oversized_edit_tokens >= 2_500 {
        out.push(CandidateLesson {
            id: "oversized-edit-diff",
            severity: LessonSeverity::Medium,
            category: "Edit Hygiene",
            title: "Keep file edits surgical instead of rewriting large files",
            recommendation: "Prefer targeted hunks and `ast_slice` context over full-file rewrites when edit spans exceed ~2.5k tokens.".to_string(),
            app_file: "src/workspace.rs",
            evidence: format!(
                "{loc}: largest `edit` span was ~{} tokens ({} edit calls)",
                compact_tokens(m.oversized_edit_tokens),
                m.edit_count,
            ),
        });
    }

    if m.duration_ms >= 60_000 {
        out.push(CandidateLesson {
            id: "slow-turn",
            severity: LessonSeverity::Medium,
            category: "Latency",
            title: "Surface slow turns and run fast checks before full builds",
            recommendation: "Highlight turns >= 60s in SPANS and encourage targeted checks (typecheck / single test) before heavier full build or model-check commands.".to_string(),
            app_file: "src/workspace/monitor_view.rs",
            evidence: format!(
                "{loc}: took {} across {} spans ({} edits, {} runs)",
                format_duration(m.duration_ms),
                m.span_count,
                m.edit_count,
                m.run_count,
            ),
        });
    }

    if let Some((ref tag, count)) = m.repeated_tag {
        out.push(CandidateLesson {
            id: "tool-loop",
            severity: LessonSeverity::Medium,
            category: "Loop Guard",
            title: "Batch edits and add loop guard for repeated tool passes",
            recommendation: "When the same tool tag repeats 4+ times in one turn, prompt the agent to pause, diagnose root cause, and batch the next fix pass.".to_string(),
            app_file: "src/workspace/monitor_view.rs",
            evidence: format!("{loc}: `{tag}` executed {count}x in one turn"),
        });
    }

    if m.denied > 0 {
        out.push(CandidateLesson {
            id: "denied-tool-call",
            severity: LessonSeverity::High,
            category: "Permissions",
            title: "Review denied tool calls for overly noisy prompts",
            recommendation: "Inspect recurring denied tool calls and expand safe read-only auto-approval rules where appropriate.".to_string(),
            app_file: "src/settings.rs",
            evidence: format!("{loc}: {} denied tool call(s)", m.denied),
        });
    }

    if matches!(m.stop.as_str(), "failed" | "refused" | "limit") {
        out.push(CandidateLesson {
            id: "turn-error",
            severity: LessonSeverity::High,
            category: "Reliability",
            title: "Recover cleanly from failed, refused, or limit-stopped turns",
            recommendation: "Offer one-click handoff with a diagnostic note when a turn ends in failure, refusal, or token limit.".to_string(),
            app_file: "src/workspace.rs",
            evidence: format!("{loc}: ended with status `{}`", m.stop),
        });
    }

    if m.has_scratch_artifact {
        out.push(CandidateLesson {
            id: "scratch-artifact",
            severity: LessonSeverity::Low,
            category: "Durability",
            title: "Promote verified scratch artifacts into the repo",
            recommendation: "Suggest moving verified specs or scripts edited inside `scratch/` into the repository so future threads can find and reuse them.".to_string(),
            app_file: "src/workspace/monitor_view.rs",
            evidence: format!("{loc}: edited or ran a file inside `scratch/`"),
        });
    }

    out
}

fn load_ledger(path: &Path) -> LessonLedger {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<LessonLedger>(&raw).ok())
        .unwrap_or_default()
}

/// Sync user-edited `[x]` / `[ ]` checkmarks from `self-improvements.md` back into
/// `ledger.lessons` so manual checkoffs survive subsequent turn updates.
fn sync_done_from_markdown(md_file: &Path, ledger: &mut LessonLedger) {
    let Ok(raw) = std::fs::read_to_string(md_file) else {
        return;
    };
    let mut states: HashMap<String, bool> = HashMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        let (done, rest) = if let Some(r) = trimmed
            .strip_prefix("### [x] ")
            .or_else(|| trimmed.strip_prefix("### [X] "))
        {
            (true, r)
        } else if let Some(r) = trimmed.strip_prefix("### [ ] ") {
            (false, r)
        } else {
            continue;
        };
        // Strip leading `[HIGH] ` / `[MED] ` / `[LOW] ` severity tag if present.
        let after_sev = rest
            .strip_prefix('[')
            .and_then(|s| s.split_once("] "))
            .map(|(_, tail)| tail)
            .unwrap_or(rest);
        // Strip trailing ` (`Category`, ×N)` metadata if present.
        let title = after_sev
            .rsplit_once(" (`")
            .map(|(head, _)| head)
            .unwrap_or(after_sev)
            .trim();
        if !title.is_empty() {
            states.insert(title.to_string(), done);
        }
    }
    for lesson in &mut ledger.lessons {
        if let Some(&done) = states.get(&lesson.title) {
            lesson.done = done;
        }
    }
}

fn render_markdown(ledger: &LessonLedger) -> String {
    let mut sorted = ledger.lessons.clone();
    sorted.sort_by(|a, b| {
        a.done
            .cmp(&b.done)
            .then_with(|| a.severity.rank().cmp(&b.severity.rank()))
            .then_with(|| b.occurrences.cmp(&a.occurrences))
            .then_with(|| b.last_seen_at.cmp(&a.last_seen_at))
    });

    let open_count = sorted.iter().filter(|l| !l.done).count();
    let mut out = format!(
        "# Self-Improvements (Curated from SPANS)\n\n\
         Automatically updated after each completed turn from trace telemetry.\n\
         Click any item below and ask your agent to implement it in this app.\n\n\
         - Open lessons: **{open_count}**\n\
         - Turns analyzed: **{}**\n\
         - Heavy-turn auto-handoff: >= {} turn tokens, or >= {} with >= {} tokens, or turn #{} with >= {} tokens\n\n\
         ## Backlog\n\n",
        ledger.turns_analyzed,
        compact_tokens(HEAVY_TURN_TOKENS),
        format_duration(LONG_TURN_MS),
        compact_tokens(LONG_TURN_TOKENS),
        DEEP_THREAD_TURNS,
        compact_tokens(DEEP_THREAD_TURN_TOKENS),
    );

    if sorted.is_empty() {
        out.push_str(
            "_No lessons recorded yet. Keep working and completed turns will populate this list automatically._\n",
        );
        return out;
    }

    for entry in sorted {
        let check = if entry.done { "x" } else { " " };
        out.push_str(&format!(
            "### [{check}] [{}] {} (`{}`, ×{})\n\
             - **Area:** `{}`\n\
             - **Action:** {}\n\
             - **Latest evidence:** {}\n\n",
            entry.severity.label(),
            entry.title,
            entry.category,
            entry.occurrences,
            entry.app_file,
            entry.recommendation,
            entry.last_evidence,
        ));
    }

    out.push_str(
        "---\n\n\
         > Tip: Mark an item `[x]` after implementing it, or tell the agent:\n\
         > \"Implement the top open item from `self-improvements.md`.\"\n",
    );
    out
}

fn write_ledger_and_md(ledger_file: &Path, md_file: &Path, ledger: &LessonLedger) -> std::io::Result<()> {
    if let Some(parent) = ledger_file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(ledger).unwrap_or_else(|_| "{}".to_string());
    std::fs::write(ledger_file, json)?;
    std::fs::write(md_file, render_markdown(ledger))?;
    Ok(())
}

/// Analyze a completed turn, update `self-improvements.json` and
/// `self-improvements.md`, and return `(md_path, open_lesson_count)`.
pub fn record_turn(metrics: &TurnMetrics) -> Option<(PathBuf, usize)> {
    let ledger_file = ledger_path()?;
    let md_file = markdown_path()?;
    record_turn_at(&ledger_file, &md_file, metrics, crate::model::now_ms())
}

fn record_turn_at(
    ledger_file: &Path,
    md_file: &Path,
    metrics: &TurnMetrics,
    now_ms: i64,
) -> Option<(PathBuf, usize)> {
    let mut ledger = load_ledger(ledger_file);
    sync_done_from_markdown(md_file, &mut ledger);
    ledger.turns_analyzed = ledger.turns_analyzed.saturating_add(1);
    ledger.updated_at = now_ms;

    for cand in extract_lessons(metrics) {
        if let Some(existing) = ledger.lessons.iter_mut().find(|l| l.id == cand.id) {
            existing.occurrences = existing.occurrences.saturating_add(1);
            existing.last_seen_at = now_ms;
            existing.last_evidence = cand.evidence;
            if existing.severity.rank() > cand.severity.rank() {
                existing.severity = cand.severity;
            }
        } else {
            ledger.lessons.push(LessonEntry {
                id: cand.id.to_string(),
                severity: cand.severity,
                category: cand.category.to_string(),
                title: cand.title.to_string(),
                recommendation: cand.recommendation,
                app_file: cand.app_file.to_string(),
                occurrences: 1,
                first_seen_at: now_ms,
                last_seen_at: now_ms,
                last_evidence: cand.evidence,
                done: false,
            });
        }
    }

    write_ledger_and_md(ledger_file, md_file, &ledger).ok()?;
    let open = ledger.lessons.iter().filter(|l| !l.done).count();
    Some((md_file.to_path_buf(), open))
}

/// Return the number of open curated lessons (reading the ledger if present).
pub fn open_lesson_count() -> usize {
    let Some(path) = ledger_path() else {
        return 0;
    };
    load_ledger(&path)
        .lessons
        .iter()
        .filter(|l| !l.done)
        .count()
}

/// Ensure `self-improvements.md` exists on disk and return its path.
pub fn ensure_markdown_exists() -> Option<PathBuf> {
    let ledger_file = ledger_path()?;
    let md_file = markdown_path()?;
    if !md_file.exists() {
        let ledger = load_ledger(&ledger_file);
        write_ledger_and_md(&ledger_file, &md_file, &ledger).ok()?;
    }
    Some(md_file)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_turn_47() -> TurnMetrics {
        TurnMetrics {
            thread_title: "Storefront Content and Copy Update".into(),
            turn_number: 47,
            model: "gemini-helium".into(),
            duration_ms: 82_000,
            tokens_total: 1_500_000,
            tokens_input: 24_800,
            tokens_output: 11_300,
            cache_read: 1_500_000,
            cost: 0.0,
            denied: 0,
            stop: "finished".into(),
            span_count: 13,
            edit_count: 6,
            run_count: 4,
            oversized_run_tokens: 2_572,
            oversized_edit_tokens: 2_974,
            has_scratch_artifact: true,
            repeated_tag: Some(("edit".into(), 6)),
        }
    }

    #[test]
    fn evaluates_heavy_turn_triggers() {
        let m = sample_turn_47();
        let trigger = evaluate_heavy_turn(&m).expect("1.5M turn should trigger auto-handoff");
        assert!(trigger.reason.contains("1.5M"));
        assert!(trigger.reason.contains("47"));

        let light = TurnMetrics {
            turn_number: 2,
            duration_ms: 8_000,
            tokens_total: 42_000,
            cache_read: 20_000,
            ..Default::default()
        };
        assert!(evaluate_heavy_turn(&light).is_none());

        let deep = TurnMetrics {
            turn_number: 32,
            duration_ms: 40_000,
            tokens_total: 600_000,
            cache_read: 550_000,
            ..Default::default()
        };
        assert!(evaluate_heavy_turn(&deep).is_some());

        let failed = TurnMetrics {
            turn_number: 3,
            stop: "failed".into(),
            tokens_total: 35_000,
            ..Default::default()
        };
        let ft = evaluate_heavy_turn(&failed).expect("failed turn should hand off with attention");
        assert!(ft.needs_attention);
        assert!(ft.format_guidance().contains("Needs user attention"));

        let denied = TurnMetrics {
            turn_number: 4,
            denied: 2,
            stop: "finished".into(),
            ..Default::default()
        };
        let dt = evaluate_heavy_turn(&denied).expect("repeated denials should hand off");
        assert!(dt.needs_attention);
        assert!(dt.format_guidance().contains("denied"));

        let looped = TurnMetrics {
            turn_number: 5,
            repeated_tag: Some(("run".into(), 6)),
            stop: "finished".into(),
            ..Default::default()
        };
        let lt = evaluate_heavy_turn(&looped).expect("stuck tool loop should hand off");
        assert!(lt.needs_attention);
        assert!(lt.format_guidance().contains("loop"));

        let exploration = TurnMetrics {
            turn_number: 1,
            duration_ms: 63_000,
            tokens_total: 306_000,
            cache_read: 241_000,
            repeated_tag: Some(("read".into(), 14)),
            stop: "finished".into(),
            ..Default::default()
        };
        assert!(
            evaluate_heavy_turn(&exploration).is_none(),
            "read-only exploration should not trigger a loop auto-handoff"
        );

        let big_turn_one = TurnMetrics {
            turn_number: 1,
            duration_ms: 465_000,
            tokens_total: 3_700_000,
            tokens_input: 150_000,
            tokens_output: 50_000,
            cache_read: 3_500_000,
            repeated_tag: Some(("read".into(), 47)),
            stop: "finished".into(),
            ..Default::default()
        };
        assert!(
            evaluate_heavy_turn(&big_turn_one).is_none(),
            "big healthy turn #1 with high cache reads should not auto-handoff"
        );
    }

    #[test]
    fn records_deduplicated_lessons_and_renders_markdown() {
        let dir = std::env::temp_dir().join(format!("chat-trace-learn-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let ledger_file = dir.join("self-improvements.json");
        let md_file = dir.join("self-improvements.md");

        let m = sample_turn_47();
        let (_, open_1) = record_turn_at(&ledger_file, &md_file, &m, 1000).unwrap();
        assert_eq!(open_1, 7);

        let (_, open_2) = record_turn_at(&ledger_file, &md_file, &m, 2000).unwrap();
        assert_eq!(open_2, 7, "duplicate lessons increment occurrences instead of duplicating");

        let ledger = load_ledger(&ledger_file);
        assert_eq!(ledger.turns_analyzed, 2);
        assert!(ledger.lessons.iter().all(|l| l.occurrences == 2));

        let md = std::fs::read_to_string(&md_file).unwrap();
        assert!(md.contains("# Self-Improvements (Curated from SPANS)"));
        assert!(md.contains("Auto-handoff earlier when per-turn cache reads spike"));
        assert!(md.contains("Trim or spill verbose passing command output"));
        assert!(md.contains("Keep file edits surgical instead of rewriting large files"));
        assert!(md.contains("Promote verified scratch artifacts into the repo"));
        assert!(md.contains("×2"));

        // Verify user `[x]` checkmarks in self-improvements.md persist across later turns.
        let checked_md = md.replacen(
            "### [ ] [HIGH] Auto-handoff earlier when per-turn cache reads spike",
            "### [x] [HIGH] Auto-handoff earlier when per-turn cache reads spike",
            1,
        );
        std::fs::write(&md_file, checked_md).unwrap();
        let (_, open_3) = record_turn_at(&ledger_file, &md_file, &m, 3000).unwrap();
        assert_eq!(open_3, 6, "checked-off lesson must stay done on subsequent turns");
        let md_after = std::fs::read_to_string(&md_file).unwrap();
        assert!(md_after.contains("### [x] [HIGH] Auto-handoff earlier when per-turn cache reads spike"));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
