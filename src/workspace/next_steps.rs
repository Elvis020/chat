//! High-signal post-turn next-step suggestions combining zero-token workspace
//! ground truth (Layer 1) with optional, stream-stripped semantic hints emitted
//! by the active agent at zero extra round-trips (Layer 2).
use crate::{
    agent::{Kind, Status, Step},
    model::{Block, Thread, ThreadState},
    shadow_verifier::{ShadowVerifyResult, ShadowVerifyStatus},
};
use serde::Deserialize;
use std::collections::HashSet;
use std::path::Path;

/// Maximum actionable suggestion pills shown above the composer at once.
const MAX_SUGGESTIONS: usize = 3;
/// Maximum agent-emitted semantic suggestions kept per turn.
const MAX_AGENT_SUGGESTIONS: usize = 2;
/// Marker prefix inside an HTML comment at the end of an assistant reply.
const COMMENT_OPEN: &str = "<!--";
const NEXT_PREFIX: &str = "next:";
const COMMENT_CLOSE: &str = "-->";

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum NextStepAction {
    /// Prompt suggestion: sends immediately when `next_step_auto_submit` is on,
    /// or fills the composer when off (and `⌥Click` / right-click toggles).
    Prompt(String),
    /// Shadow-verifier repair prompt.
    ShadowFix(String),
    /// Local 0-token action: open the Changes/Diff side tab.
    OpenChanges,
    /// Local 0-token action: hand off to a fresh thread.
    FreshHandoff,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NextStepTone {
    Alert,
    Local,
    Prompt,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct NextStep {
    pub label: String,
    pub tooltip: String,
    pub action: NextStepAction,
    pub tone: NextStepTone,
}

#[derive(Deserialize)]
struct RawNextItem {
    label: String,
    prompt: String,
}

/// Strip a trailing `<!-- next: [...] -->` comment from assistant prose so it
/// never renders in markdown or copies to the clipboard. While `streaming` is
/// true, also hides an incomplete trailing prefix of `<!-- next:` so raw markup
/// never flickers on screen.
pub(crate) fn strip_next_steps_for_display(text: &str, streaming: bool) -> &str {
    let trimmed = text.trim_end();
    if let Some(open_idx) = trimmed.rfind(COMMENT_OPEN) {
        let tail = &trimmed[open_idx + COMMENT_OPEN.len()..];
        let after_ws = tail.trim_start();
        if let Some(rest) = after_ws.strip_prefix(NEXT_PREFIX) {
            if let Some(close_rel) = rest.find(COMMENT_CLOSE) {
                let after_close = &rest[close_rel + COMMENT_CLOSE.len()..];
                if after_close.trim().is_empty() {
                    return trimmed[..open_idx].trim_end();
                }
            } else if streaming {
                return trimmed[..open_idx].trim_end();
            }
        } else if streaming && is_prefix_of_next_tag(after_ws) {
            return trimmed[..open_idx].trim_end();
        }
    }
    if streaming {
        // Hide a partial `<!--` opening (`<`, `<!`, `<!-`) right at the stream tail.
        for partial in ["<!-", "<!", "<"] {
            if let Some(stripped) = trimmed.strip_suffix(partial) {
                if stripped.is_empty() || stripped.ends_with('\n') || stripped.ends_with(' ') {
                    return stripped.trim_end();
                }
            }
        }
    }
    text
}

fn is_prefix_of_next_tag(s: &str) -> bool {
    !s.is_empty() && s.len() < NEXT_PREFIX.len() && NEXT_PREFIX.starts_with(s)
}

/// Parse validated, non-generic `(label, prompt)` pairs from a trailing
/// `<!-- next: [...] -->` comment in the final assistant text block.
pub(crate) fn parse_agent_next_steps(text: &str) -> Vec<(String, String)> {
    let trimmed = text.trim_end();
    let Some(open_idx) = trimmed.rfind(COMMENT_OPEN) else {
        return Vec::new();
    };
    let tail = &trimmed[open_idx + COMMENT_OPEN.len()..];
    let Some(rest) = tail.trim_start().strip_prefix(NEXT_PREFIX) else {
        return Vec::new();
    };
    let Some(close_rel) = rest.find(COMMENT_CLOSE) else {
        return Vec::new();
    };
    if !rest[close_rel + COMMENT_CLOSE.len()..].trim().is_empty() {
        return Vec::new();
    }
    let json_slice = rest[..close_rel].trim();
    let Ok(items) = serde_json::from_str::<Vec<RawNextItem>>(json_slice) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in items {
        let label = collapse_ws(&item.label);
        let prompt = collapse_ws(&item.prompt);
        if is_low_signal(&label, &prompt) {
            continue;
        }
        let norm = normalize_key(&label);
        if !seen.insert(norm) {
            continue;
        }
        out.push((truncate_chars(&label, 44), prompt));
        if out.len() >= MAX_AGENT_SUGGESTIONS {
            break;
        }
    }
    out
}

fn collapse_ws(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_key(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric() || c.is_whitespace())
        .collect::<String>()
        .to_ascii_lowercase()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
    while out.ends_with(' ') {
        out.pop();
    }
    out.push('…');
    out
}

/// Reject vague, generic, or overly verbose suggestions that cause banner blindness.
fn is_low_signal(label: &str, prompt: &str) -> bool {
    let label_len = label.chars().count();
    let prompt_len = prompt.chars().count();
    if !(3..=56).contains(&label_len) || !(8..=420).contains(&prompt_len) {
        return true;
    }
    let l = label.to_ascii_lowercase();
    let p = prompt.to_ascii_lowercase();
    const BANNED: &[&str] = &[
        "explain more",
        "tell me more",
        "elaborate",
        "summarize",
        "give me an overview",
        "walk me through",
        "help me understand",
        "any other questions",
        "anything else",
        "what else",
        "next steps",
        "add documentation",
        "write documentation",
        "add comments",
        "refactor for readability",
        "clean up code",
        "improve code quality",
        "optimize performance",
        "review code",
        "sounds good",
        "thank you",
    ];
    if BANNED
        .iter()
        .any(|bad| l == *bad || l.starts_with(bad) || p.starts_with(bad))
    {
        return true;
    }
    // Reject bare single-word generic labels like "Continue" or "More" without target context.
    matches!(
        l.as_str(),
        "continue" | "more" | "details" | "explain" | "help" | "ok" | "done"
    )
}

fn is_verification_command(title: &str) -> bool {
    let lower = title.to_ascii_lowercase();
    [
        "test",
        "check",
        "typecheck",
        "tsc",
        "build",
        "lint",
        "clippy",
        "pytest",
        "jest",
        "vitest",
        "rspec",
        "verify",
        "fmt",
        "eslint",
        "biome",
    ]
    .iter()
    .any(|kw| lower.contains(kw))
}

fn is_code_file(name: &str) -> bool {
    let Some(ext) = Path::new(name).extension().and_then(|e| e.to_str()) else {
        return false;
    };
    matches!(
        ext.to_ascii_lowercase().as_str(),
        "rs" | "ts"
            | "tsx"
            | "js"
            | "jsx"
            | "mjs"
            | "cjs"
            | "py"
            | "go"
            | "java"
            | "kt"
            | "swift"
            | "c"
            | "cc"
            | "cpp"
            | "h"
            | "hpp"
            | "rb"
            | "php"
            | "cs"
            | "vue"
            | "svelte"
            | "zig"
    )
}

fn compact_tool_name(raw: &str) -> String {
    let first = raw.lines().next().unwrap_or(raw).trim();
    let stripped = first.strip_prefix("File ").unwrap_or(first);
    if stripped.contains('/') && !stripped.contains(' ') {
        if let Some(name) = Path::new(stripped).file_name().and_then(|n| n.to_str()) {
            return name.to_string();
        }
    }
    truncate_chars(stripped, 30)
}

fn push_unique(out: &mut Vec<NextStep>, seen_labels: &mut HashSet<String>, step: NextStep) {
    if out.len() >= MAX_SUGGESTIONS {
        return;
    }
    let key = normalize_key(&step.label);
    if seen_labels.insert(key) {
        out.push(step);
    }
}

/// Compute 0..=3 high-signal next-step pills for the completed turn on `thread`.
pub(super) fn compute_next_steps(
    thread: &Thread,
    shadow: Option<&ShadowVerifyResult>,
    token_cap: u64,
    has_project_root: bool,
) -> Vec<NextStep> {
    if thread.state.busy() || thread.blocks.is_empty() {
        return Vec::new();
    }
    let Some(last_user_idx) = thread
        .blocks
        .iter()
        .rposition(|b| matches!(b, Block::User(_)))
    else {
        return Vec::new();
    };
    let turn_blocks = &thread.blocks[last_user_idx + 1..];
    if turn_blocks.is_empty() {
        return Vec::new();
    }

    let mut edited_files: Vec<String> = Vec::new();
    let mut edited_seen: HashSet<String> = HashSet::new();
    let mut push_edited = |path: &Path| {
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            if edited_seen.insert(name.to_string()) {
                edited_files.push(name.to_string());
            }
        }
    };

    let mut ran_verification = false;
    let mut failed_tool: Option<String> = None;
    let mut last_text: Option<&str> = None;

    for block in turn_blocks {
        match block {
            Block::Tool(tool) => {
                for diff in &tool.diffs {
                    push_edited(&diff.path);
                }
                if tool.kind == Kind::Edit {
                    for loc in &tool.locations {
                        push_edited(loc);
                    }
                }
                if tool.kind == Kind::Execute && is_verification_command(&tool.title) {
                    ran_verification = true;
                }
                if tool.status == Status::Failed {
                    failed_tool = Some(compact_tool_name(&tool.title));
                }
            }
            Block::Text(text) if !text.trim().is_empty() => {
                last_text = Some(text.as_str());
            }
            _ => {}
        }
    }

    if let Some(summary) = thread
        .turn_diffs
        .iter()
        .rev()
        .find(|d| d.turn_block == last_user_idx)
    {
        for file in &summary.files {
            push_edited(&file.path);
        }
    }

    let shadow_failed = matches!(
        shadow.map(|s| &s.status),
        Some(ShadowVerifyStatus::Failed { .. })
    );
    let shadow_passed = matches!(shadow.map(|s| &s.status), Some(ShadowVerifyStatus::Passed));

    let mut steps = Vec::new();
    let mut seen_labels = HashSet::new();

    // 1. Shadow verifier failure takes top priority.
    if let Some(res) = shadow
        && let ShadowVerifyStatus::Failed {
            error_count,
            repair_prompt,
            ..
        } = &res.status
    {
        push_unique(
            &mut steps,
            &mut seen_labels,
            NextStep {
                label: format!(
                    "Shadow check ({}): {} {} · Auto-Fix",
                    res.check_name,
                    error_count,
                    if *error_count == 1 { "error" } else { "errors" }
                ),
                tooltip: "Send the shadow verifier's error output to the agent to fix".to_string(),
                action: NextStepAction::ShadowFix(repair_prompt.clone()),
                tone: NextStepTone::Alert,
            },
        );
    }

    // 2. Remaining unfinished steps in the live plan checklist.
    if thread.state == ThreadState::Done
        && let Some(next_plan) = thread
            .plan
            .iter()
            .find(|(step, _)| matches!(step, Step::Doing | Step::Todo))
            .map(|(_, text)| text.trim())
            .filter(|t| !t.is_empty())
    {
        push_unique(
            &mut steps,
            &mut seen_labels,
            NextStep {
                label: format!("Continue: {}", truncate_chars(next_plan, 32)),
                tooltip: format!("Continue with the next plan step: {next_plan}"),
                action: NextStepAction::Prompt(format!("Continue with the next step: {next_plan}")),
                tone: NextStepTone::Prompt,
            },
        );
    }

    // 3. Recovery chip when a tool call failed in the last turn (and shadow didn't already capture it).
    if !shadow_failed && let Some(cmd) = failed_tool {
        push_unique(
            &mut steps,
            &mut seen_labels,
            NextStep {
                label: format!("Fix {}", truncate_chars(&cmd, 28)),
                tooltip: format!("Investigate and fix the failed `{cmd}` step"),
                action: NextStepAction::Prompt(format!(
                    "Investigate and fix why `{cmd}` failed in the previous turn."
                )),
                tone: NextStepTone::Prompt,
            },
        );
    }

    // 4. Layer 2: concrete semantic suggestions emitted by the active agent.
    let mut has_verify_suggestion = shadow_failed;
    if let Some(text) = last_text {
        for (label, prompt) in parse_agent_next_steps(text) {
            let asks_to_test =
                is_verification_command(&label) && !label.to_ascii_lowercase().contains("add");
            if asks_to_test && (ran_verification || shadow_passed) {
                continue;
            }
            if is_verification_command(&label) {
                has_verify_suggestion = true;
            }
            push_unique(
                &mut steps,
                &mut seen_labels,
                NextStep {
                    tooltip: prompt.clone(),
                    label,
                    action: NextStepAction::Prompt(prompt),
                    tone: NextStepTone::Prompt,
                },
            );
        }
    }

    // 5. Untested code edits: offer a targeted verification prompt when nothing verified the turn.
    let code_edits: Vec<&String> = edited_files.iter().filter(|f| is_code_file(f)).collect();
    if !code_edits.is_empty() && !ran_verification && !shadow_passed && !has_verify_suggestion {
        let (label, prompt) = if code_edits.len() == 1 {
            let file = code_edits[0];
            (
                format!("Verify {}", truncate_chars(file, 26)),
                format!("Run the relevant checks and tests to verify the changes in {file}."),
            )
        } else {
            let sample = code_edits
                .iter()
                .take(4)
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", ");
            (
                format!("Verify {} edited files", code_edits.len()),
                format!("Run the relevant checks and tests to verify the changes in {sample}."),
            )
        };
        push_unique(
            &mut steps,
            &mut seen_labels,
            NextStep {
                tooltip: prompt.clone(),
                label,
                action: NextStepAction::Prompt(prompt),
                tone: NextStepTone::Prompt,
            },
        );
    }

    // 6. Local 0-token app actions (only when room remains).
    if has_project_root && !edited_files.is_empty() && !shadow_failed {
        push_unique(
            &mut steps,
            &mut seen_labels,
            NextStep {
                label: "Review diff".to_string(),
                tooltip: "Open the Changes panel to inspect edited files (instant · 0 tokens)"
                    .to_string(),
                action: NextStepAction::OpenChanges,
                tone: NextStepTone::Local,
            },
        );
    }

    let heavy_context =
        thread
            .context_handoff_limit(token_cap)
            .is_some_and(|(used, window, limit)| {
                (window > 0 && used.saturating_mul(100) >= window.saturating_mul(70))
                    || (limit > 0 && used.saturating_mul(100) >= limit.saturating_mul(85))
            });
    if heavy_context {
        push_unique(
            &mut steps,
            &mut seen_labels,
            NextStep {
                label: "Fresh thread".to_string(),
                tooltip: "Context is heavy — hand off to a fresh thread with a compact digest (instant · 0 tokens)".to_string(),
                action: NextStepAction::FreshHandoff,
                tone: NextStepTone::Local,
            },
        );
    }

    steps
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::FileDiff;
    use crate::model::{Message, ToolCall};
    use std::path::PathBuf;

    #[test]
    fn strips_complete_and_streaming_next_comment_without_touching_normal_comments() {
        let full = "Fixed the clock race in sidebar.rs.\n\n<!-- next: [{\"label\":\"Fix launcher.rs too\",\"prompt\":\"Use a single now_ms snapshot in src/workspace/launcher.rs\"}] -->";
        assert_eq!(
            strip_next_steps_for_display(full, false),
            "Fixed the clock race in sidebar.rs."
        );

        let partial = "Fixed the race.\n\n<!-- next: [{\"label\":\"Fix";
        assert_eq!(
            strip_next_steps_for_display(partial, true),
            "Fixed the race."
        );

        let partial_open = "Fixed the race.\n\n<!-";
        assert_eq!(
            strip_next_steps_for_display(partial_open, true),
            "Fixed the race."
        );

        let normal_comment = "Keep this <!-- normal comment --> visible";
        assert_eq!(
            strip_next_steps_for_display(normal_comment, false),
            normal_comment
        );
    }

    #[test]
    fn parser_filters_generic_filler_and_keeps_specific_items() {
        let raw = "Done.\n<!-- next: [\
            {\"label\":\"Explain more\",\"prompt\":\"Explain how this works in more detail\"},\
            {\"label\":\"Fix launcher.rs race\",\"prompt\":\"Use last_active_at(now_ms) in src/workspace/launcher.rs\"},\
            {\"label\":\"Add documentation\",\"prompt\":\"Write docs for this module\"},\
            {\"label\":\"Add regression test\",\"prompt\":\"Add a unit test in sidebar.rs covering two running threads\"}\
        ] -->";
        let parsed = parse_agent_next_steps(raw);
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].0, "Fix launcher.rs race");
        assert_eq!(parsed[1].0, "Add regression test");
    }

    #[test]
    fn compute_next_steps_stays_silent_for_simple_qa_turns() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Done;
        t.blocks
            .push(Block::User(Message::now("What does rustfmt do?")));
        t.blocks
            .push(Block::Text("It formats Rust source code.".into()));
        let steps = compute_next_steps(&t, None, 500_000, true);
        assert!(steps.is_empty());
    }

    #[test]
    fn compute_next_steps_surfaces_untested_edits_and_local_review_diff() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Done;
        t.blocks
            .push(Block::User(Message::now("Fix sidebar sorting")));
        t.blocks.push(Block::Tool(ToolCall {
            id: "1".into(),
            kind: Kind::Edit,
            title: "Edit sidebar.rs".into(),
            status: Status::Done,
            output: String::new(),
            diffs: vec![FileDiff {
                path: PathBuf::from("src/workspace/sidebar.rs"),
                old: Some("a".into()),
                new: "b".into(),
            }],
            locations: vec![],
        }));
        t.blocks.push(Block::Text("Updated thread_order.".into()));

        let steps = compute_next_steps(&t, None, 500_000, true);
        assert_eq!(steps.len(), 2);
        assert_eq!(steps[0].label, "Verify sidebar.rs");
        assert_eq!(steps[0].tone, NextStepTone::Prompt);
        assert_eq!(steps[1].label, "Review diff");
        assert_eq!(steps[1].action, NextStepAction::OpenChanges);
        assert_eq!(steps[1].tone, NextStepTone::Local);
    }

    #[test]
    fn compute_next_steps_prioritizes_shadow_failure_and_unfinished_plan() {
        let mut t = Thread::new(1, 0);
        t.state = ThreadState::Done;
        t.plan = vec![
            (Step::Done, "Add helper".into()),
            (Step::Todo, "Wire into preferences".into()),
        ];
        t.blocks
            .push(Block::User(Message::now("Implement feature")));
        t.blocks.push(Block::Text(
            "Halfway done.\n<!-- next: [{\"label\":\"Wire settings toggle\",\"prompt\":\"Add toggle to src/workspace/preferences.rs\"}] -->".into(),
        ));
        let shadow = ShadowVerifyResult {
            root: PathBuf::from("."),
            check_name: "cargo check".into(),
            duration_ms: 420,
            status: ShadowVerifyStatus::Failed {
                error_count: 2,
                summary: String::new(),
                repair_prompt: "Fix errors".into(),
            },
        };
        let steps = compute_next_steps(&t, Some(&shadow), 500_000, true);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].tone, NextStepTone::Alert);
        assert!(steps[0].label.contains("Auto-Fix"));
        assert!(
            steps[1]
                .label
                .starts_with("Continue: Wire into preferences")
        );
        assert_eq!(steps[2].label, "Wire settings toggle");
    }
}
