//! Inline permission prompts and agent question cards.
use super::chat::{collapse_lines, duration, middle_truncate};
use super::ui::*;
use super::*;
use crate::{
    agent::{Answer, Kind, QuestionKind, Status},
    icons::Glyph,
    model::{Ask, AskOutcome, Permission, ToolCall},
};
use gpui_component::{Icon, IconName, input::Input, tooltip::Tooltip};

/// A choice's mark: a round one for pick-one, a square one for pick-any.
fn mark(colors: Palette, square: bool, on: bool) -> Div {
    div()
        .size(px(13.))
        .flex_shrink_0()
        .flex()
        .items_center()
        .justify_center()
        .rounded(if square { px(3.) } else { px(7.) })
        .border_1()
        .border_color(rgb(if on { colors.blue } else { colors.quiet }))
        .when(on, |s| s.bg(rgb(colors.blue)))
        .when(on && square, |s| s.child(icon(IconName::Check).size(px(10.)).text_color(rgb(colors.primary_text))))
        .when(on && !square, |s| s.child(div().size(px(5.)).rounded(px(3.)).bg(rgb(colors.primary_text))))
}

/// "Question: answer", the question muted. Long questions wrap cleanly above
/// the answer so they never push the answer off-screen.
fn span_pair(colors: Palette, name: &str, answer: &str) -> Div {
    if name.chars().count() > 42 {
        col()
            .w_full()
            .min_w_0()
            .gap(px(2.))
            .child(div().min_w_0().text_color(rgb(colors.muted)).child(name.to_string()))
            .child(div().min_w_0().text_color(rgb(colors.text)).child(answer.to_string()))
    } else {
        row()
            .w_full()
            .min_w_0()
            .items_start()
            .gap_1()
            .child(div().min_w_0().text_color(rgb(colors.muted)).child(format!("{name}:")))
            .child(div().flex_1().min_w_0().child(answer.to_string()))
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum StepStatus {
    Pending,
    Active,
    Done,
    Failed,
}

struct PlannedStep {
    title: String,
    detail: String,
    glyph: Icon,
    status: StepStatus,
}

fn compact_path_for_step(path: &Path, roots: &[PathBuf]) -> String {
    for root in roots {
        if let Ok(rel) = path.strip_prefix(root) {
            return rel.display().to_string();
        }
    }
    path.display().to_string()
}

fn tool_kind_icon(kind: Kind, detail: &str) -> Icon {
    let lower = detail.to_ascii_lowercase();
    if lower.starts_with("git ") || lower.contains(" git ") {
        return Glyph::Branch.into();
    }
    match kind {
        Kind::Execute => Glyph::Terminal.into(),
        Kind::Edit => Glyph::FileDiff.into(),
        Kind::Delete => IconName::Delete.into(),
        Kind::Move => Glyph::Pencil.into(),
        Kind::Read => Glyph::FileText.into(),
        Kind::Search => IconName::Search.into(),
        Kind::Fetch => Glyph::Link.into(),
        Kind::Think => Glyph::Brain.into(),
        Kind::Other => Glyph::Zap.into(),
    }
}

fn shell_step_title(cmd: &str) -> String {
    let lower = cmd.trim().to_ascii_lowercase();
    if lower.starts_with("git push") {
        "Push commits to remote".into()
    } else if lower.starts_with("git reset") || lower.starts_with("git clean") {
        "Reset repository state".into()
    } else if lower.starts_with("git ") {
        "Run git command".into()
    } else if lower.starts_with("rm ") || lower.starts_with("rmdir ") {
        "Remove files".into()
    } else if lower.starts_with("cargo test") || lower.starts_with("npm test") || lower.starts_with("pytest") {
        "Run test suite".into()
    } else if lower.starts_with("cargo check") || lower.starts_with("cargo build") {
        "Build project".into()
    } else if lower.starts_with("cd ") {
        "Switch working directory".into()
    } else {
        "Run shell command".into()
    }
}

fn build_planned_steps(
    permission: &Permission,
    tool: Option<&ToolCall>,
    roots: &[PathBuf],
) -> Vec<PlannedStep> {
    let step_status = if permission.chosen.is_none() {
        StepStatus::Pending
    } else if permission.allowed() == Some(false) {
        StepStatus::Failed
    } else {
        match tool.map(|t| t.status) {
            Some(Status::Done) => StepStatus::Done,
            Some(Status::Failed) => StepStatus::Failed,
            Some(Status::Running | Status::Pending) => StepStatus::Active,
            None => {
                if permission.completed_at.is_some() {
                    StepStatus::Done
                } else {
                    StepStatus::Active
                }
            }
        }
    };

    if let Some(tool) = tool {
        if !tool.diffs.is_empty() {
            return tool
                .diffs
                .iter()
                .map(|diff| {
                    let rel = compact_path_for_step(&diff.path, roots);
                    let name = diff
                        .path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&rel);
                    let verb = if diff.old.is_none() { "Create" } else { "Edit" };
                    PlannedStep {
                        title: format!("{verb} {name}"),
                        detail: rel,
                        glyph: Glyph::FileDiff.into(),
                        status: step_status,
                    }
                })
                .collect();
        }
        if tool.locations.len() > 1 {
            let verb = match tool.kind {
                Kind::Read => "Read",
                Kind::Edit => "Edit",
                Kind::Delete => "Delete",
                Kind::Move => "Move",
                Kind::Search => "Search",
                Kind::Fetch => "Fetch",
                _ => "Inspect",
            };
            return tool
                .locations
                .iter()
                .map(|path| {
                    let rel = compact_path_for_step(path, roots);
                    let name = path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or(&rel);
                    PlannedStep {
                        title: format!("{verb} {name}"),
                        detail: rel.clone(),
                        glyph: tool_kind_icon(tool.kind, &rel),
                        status: step_status,
                    }
                })
                .collect();
        }
    }

    let raw_cmd = tool
        .filter(|t| !t.title.trim().is_empty())
        .map(|t| t.title.trim())
        .unwrap_or_else(|| permission.title.trim());
    let cleaned = raw_cmd
        .strip_prefix("Run ")
        .or_else(|| raw_cmd.strip_prefix("Execute "))
        .unwrap_or(raw_cmd)
        .trim();
    let kind = tool.map_or(Kind::Execute, |t| t.kind);

    if kind == Kind::Execute && cleaned.contains(" && ") {
        let parts: Vec<&str> = cleaned
            .split(" && ")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .take(6)
            .collect();
        if parts.len() > 1 {
            return parts
                .into_iter()
                .map(|part| PlannedStep {
                    title: shell_step_title(part),
                    detail: part.to_string(),
                    glyph: tool_kind_icon(Kind::Execute, part),
                    status: step_status,
                })
                .collect();
        }
    }

    let step_title = match kind {
        Kind::Execute => shell_step_title(cleaned),
        Kind::Edit => "Edit file".into(),
        Kind::Delete => "Delete file".into(),
        Kind::Move => "Move file".into(),
        Kind::Read => "Read file".into(),
        Kind::Search => "Search workspace".into(),
        Kind::Fetch => "Fetch remote resource".into(),
        Kind::Think => "Analyze context".into(),
        Kind::Other => "Run tool action".into(),
    };
    let detail = if let Some(loc) = tool.and_then(|t| t.locations.first()) {
        compact_path_for_step(loc, roots)
    } else {
        cleaned.to_string()
    };

    vec![PlannedStep {
        title: step_title,
        detail: detail.clone(),
        glyph: tool_kind_icon(kind, &detail),
        status: step_status,
    }]
}

fn approval_headline_and_summary(
    permission: &Permission,
    tool: Option<&ToolCall>,
    steps: &[PlannedStep],
    guardrail: Option<&str>,
) -> (String, String) {
    let headline = match guardrail {
        Some("Git force push") => "Force-push changes to remote?".into(),
        Some("Destructive git command") => "Run destructive git operation?".into(),
        Some("Destructive shell command") => "Run destructive shell command?".into(),
        Some("Deletes files") => "Allow agent to delete files?".into(),
        Some("Writes outside workspace") => "Allow write outside workspace?".into(),
        Some("External deployment or publish") => "Allow external deploy or publish?".into(),
        _ => match tool.map(|t| t.kind) {
            Some(Kind::Execute) => {
                if steps.len() > 1 {
                    format!("Run {} chained shell steps?", steps.len())
                } else {
                    "Allow agent to run this command?".into()
                }
            }
            Some(Kind::Edit) => {
                if steps.len() > 1 {
                    format!("Allow agent to edit {} files?", steps.len())
                } else {
                    "Allow agent to edit this file?".into()
                }
            }
            Some(Kind::Move) => "Allow agent to move files?".into(),
            Some(Kind::Fetch) => "Allow agent to access network?".into(),
            Some(Kind::Read | Kind::Search) => "Allow agent to inspect files?".into(),
            _ => "Allow agent to proceed?".into(),
        },
    };

    let summary = match guardrail {
        Some("Git force push") => "Rewrites remote branch history and may overwrite collaborator commits.".into(),
        Some("Destructive git command") => "Discards uncommitted changes or removes untracked files permanently.".into(),
        Some("Destructive shell command") => "Executes a high-impact shell command that cannot be undone automatically.".into(),
        Some("Deletes files") => "Removes files from disk as part of this step.".into(),
        Some("Writes outside workspace") => "Targets paths outside the active project folders.".into(),
        Some("External deployment or publish") => "Publishes or deploys artifacts to an external target.".into(),
        _ => {
            if steps.len() > 1 {
                format!("Review {} planned actions before the agent continues.", steps.len())
            } else if let Some(first) = steps.first() {
                format!("Will execute: {}", middle_truncate(&first.detail, 88))
            } else {
                middle_truncate(permission.title.trim(), 88)
            }
        }
    };

    (headline, summary)
}

fn step_node_badge(colors: Palette, status: StepStatus) -> AnyElement {
    match status {
        StepStatus::Pending => div()
            .size(px(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(
                icon(Glyph::CircleDashed)
                    .size(px(13.))
                    .text_color(rgb(colors.quiet)),
            )
            .into_any_element(),
        StepStatus::Active => div()
            .size(px(16.))
            .flex_shrink_0()
            .flex()
            .items_center()
            .justify_center()
            .child(spinner(colors))
            .into_any_element(),
        StepStatus::Done => div()
            .size(px(16.))
            .flex_shrink_0()
            .rounded_full()
            .bg(Hsla::from(rgb(colors.green)).opacity(0.16))
            .flex()
            .items_center()
            .justify_center()
            .child(
                icon(IconName::Check)
                    .size(px(10.))
                    .text_color(rgb(colors.green)),
            )
            .into_any_element(),
        StepStatus::Failed => div()
            .size(px(16.))
            .flex_shrink_0()
            .rounded_full()
            .bg(Hsla::from(rgb(colors.red)).opacity(0.16))
            .flex()
            .items_center()
            .justify_center()
            .child(
                icon(IconName::Close)
                    .size(px(10.))
                    .text_color(rgb(colors.red)),
            )
            .into_any_element(),
    }
}

impl Workspace {
    /// Inline permission approval card: frosted Liquid Glass preview with live
    /// wait/execution status cue, nested step timeline, guardrail footer with
    /// 600 ms hold-to-confirm for high-stakes actions, and in-place execution morph.
    pub(super) fn permission_block(
        &self,
        window: &Window,
        colors: Palette,
        permission: &Permission,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = permission.id;
        let full_title = permission.title.trim();
        let tip_text = (full_title.chars().count() > 76 || full_title.contains(['\n', '\r']))
            .then(|| middle_truncate(full_title, 600));
        let title = self.compact_title(&permission.title, 76);

        // Denied, blocked, or dismissed permissions stay as a compact quiet status row.
        if let Some(chosen) = &permission.chosen {
            let allowed = permission.allowed();
            if allowed != Some(true) {
                let blocked_plan = chosen == "Blocked (Plan)";
                let (tag_label, tint_bg, tint_fg) = if blocked_plan {
                    ("Blocked in Plan mode", colors.amber_tint, colors.amber)
                } else if allowed == Some(false) {
                    ("Denied", colors.red_tint, colors.red)
                } else {
                    ("Dismissed", colors.hover, colors.quiet)
                };
                let settled = row()
                    .id(SharedString::from(format!("permission-settled-{id}")))
                    .h(px(22.))
                    .px(px(6.))
                    .gap(px(6.))
                    .overflow_hidden()
                    .items_center()
                    .font_family(mono())
                    .text_size(px(crate::theme::scaled_mono(11.)))
                    .when_some(tip_text, |s, tip| {
                        s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(colors.corner(4.)))
                            .bg(rgb(tint_bg))
                            .text_size(px(crate::theme::scaled_mono(10.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(tint_fg))
                            .child(tag_label),
                    )
                    .child(
                        one_line(title, 18.)
                            .flex_1()
                            .min_w_0()
                            .text_color(rgb(colors.quiet)),
                    );
                return div().child(settled);
            }
            if !permission.keep_inline {
                return div();
            }
        }

        let roots = self
            .projects
            .get(self.project)
            .map(Project::roots)
            .unwrap_or_default();
        let linked_tool = self.current_thread().and_then(|thread| {
            if permission.tool.is_empty() {
                return None;
            }
            thread.blocks.iter().rev().find_map(|b| match b {
                Block::Tool(t) if t.id == permission.tool => Some(t),
                _ => None,
            })
        });

        let guardrail = permission.guardrail_reason(linked_tool, &roots);
        let high_stakes = guardrail.is_some();
        let is_pending = permission.chosen.is_none();
        let steps = build_planned_steps(permission, linked_tool, &roots);
        let (headline, summary) = approval_headline_and_summary(permission, linked_tool, &steps, guardrail);

        let now = crate::model::now_ms();
        let is_done = !is_pending
            && (permission.completed_at.is_some()
                || linked_tool.is_some_and(|t| matches!(t.status, Status::Done | Status::Failed)));
        let is_failed = !is_pending && linked_tool.is_some_and(|t| t.status == Status::Failed);

        // 1. Live status cue directly above the card.
        let status_cue = if is_pending {
            let started = permission
                .requested_at
                .or_else(|| self.current_thread().and_then(Thread::waiting_since));
            let wait_ms = started.map(|t| (now - t).max(0) as u64).unwrap_or(0);
            let cue_text = if wait_ms >= 1000 {
                format!("Waiting for approval · {}", duration(wait_ms))
            } else {
                "Waiting for approval".to_string()
            };
            row()
                .gap(px(6.))
                .px(px(2.))
                .items_center()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.amber))
                .child(pulsating_dot(("perm-wait-dot", id), colors.amber))
                .child(cue_text)
        } else if !is_done {
            let exec_ms = permission
                .answered_at
                .map(|t| (now - t).max(0) as u64)
                .unwrap_or(0);
            let cue_text = if exec_ms >= 1000 {
                format!("Executing approved actions · {}", duration(exec_ms))
            } else {
                "Executing approved actions…".to_string()
            };
            row()
                .gap(px(6.))
                .px(px(2.))
                .items_center()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.muted))
                .child(spinner(colors))
                .child(cue_text)
        } else {
            let worked_ms = match (permission.answered_at, permission.completed_at) {
                (Some(a), Some(c)) => (c - a).max(0) as u64,
                _ => 0,
            };
            let cue_text = if is_failed {
                if worked_ms >= 1000 {
                    format!("Failed after {}", duration(worked_ms))
                } else {
                    "Action failed".to_string()
                }
            } else if worked_ms >= 1000 {
                format!("Worked for {}", duration(worked_ms))
            } else {
                "Completed".to_string()
            };
            row()
                .gap(px(6.))
                .px(px(2.))
                .items_center()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(if is_failed { colors.red } else { colors.quiet }))
                .child(
                    icon(if is_failed { IconName::Close } else { IconName::Check })
                        .size(px(12.))
                        .text_color(rgb(if is_failed { colors.red } else { colors.green })),
                )
                .child(cue_text)
        };

        // 2. Nested vertical step timeline inside a rounded inner container.
        let mut timeline = col()
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .rounded(px(colors.corner(8.)))
            .bg(Hsla::from(rgb(colors.panel)).opacity(if colors.glass() { 0.56 } else { 0.82 }))
            .border_1()
            .border_color(Hsla::from(rgb(colors.row_border)).opacity(0.85));

        let step_count = steps.len();
        for (idx, step) in steps.into_iter().enumerate() {
            let has_next = idx + 1 < step_count;
            let detail_full = step.detail.clone();
            let detail_short = middle_truncate(&step.detail, 78);
            let show_detail_tip = step.detail.chars().count() > 78;

            let left_rail = col()
                .w(px(18.))
                .flex_shrink_0()
                .items_center()
                .pt(px(2.))
                .child(step_node_badge(colors, step.status))
                .when(has_next, |s| {
                    s.child(
                        div()
                            .w(px(1.))
                            .flex_1()
                            .min_h(px(14.))
                            .my(px(2.))
                            .bg(rgb(colors.row_border)),
                    )
                });

            let step_body = col()
                .flex_1()
                .min_w_0()
                .gap(px(2.))
                .when(has_next, |s| s.pb(px(8.)))
                .child(
                    div()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(match step.status {
                            StepStatus::Done => colors.muted,
                            StepStatus::Failed => colors.red,
                            _ => colors.text,
                        }))
                        .child(step.title),
                )
                .child(
                    row()
                        .id(SharedString::from(format!("perm-step-{id}-{idx}")))
                        .gap(px(5.))
                        .items_center()
                        .text_size(px(crate::theme::scaled_mono(11.)))
                        .font_family(mono())
                        .text_color(rgb(colors.quiet))
                        .when(show_detail_tip, |s| {
                            s.tooltip(move |w, cx| Tooltip::new(detail_full.clone()).build(w, cx))
                        })
                        .child(step.glyph.size(px(11.5)).flex_shrink_0().text_color(rgb(colors.muted)))
                        .child(one_line(detail_short, 16.).flex_1().min_w_0()),
                );

            timeline = timeline.child(div().flex().gap(px(8.)).child(left_rail).child(step_body));
        }

        // 3. Guardrail footer with Hold-to-Approve (for high-stakes) or single-click Approve.
        let active_hold = self
            .approval_hold
            .as_ref()
            .filter(|h| h.permission_id == id && is_pending);
        let hold_progress = if let Some(hold) = active_hold {
            window.request_animation_frame();
            (hold.started_at.elapsed().as_secs_f32() / hold.duration.as_secs_f32()).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let is_holding = active_hold.is_some();

        let primary_allow = permission
            .answers
            .iter()
            .enumerate()
            .find(|(_, a)| a.allow)
            .map(|(i, a)| (i, a.clone()));
        let primary_deny = permission
            .answers
            .iter()
            .enumerate()
            .find(|(_, a)| !a.allow)
            .map(|(i, a)| (i, a.clone()));

        let mut footer_actions = row().items_center().gap(px(6.)).flex_shrink_0();

        if let Some((deny_idx, deny)) = primary_deny.clone() {
            let (answer_id, answer_name) = (deny.id.clone(), deny.name.clone());
            footer_actions = footer_actions.child(
                row()
                    .id(SharedString::from(format!("answer-{id}-{deny_idx}")))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(colors.corner(6.)))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .tooltip(|w, cx| Tooltip::new("Not now · N").build(w, cx))
                    .child("Not now")
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.answer(id, Some((answer_id.clone(), answer_name.clone())), cx)
                    })),
            );
        } else {
            footer_actions = footer_actions.child(
                row()
                    .id(SharedString::from(format!("permission-cancel-{id}")))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(colors.corner(6.)))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.quiet))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.red)))
                    .tooltip(|w, cx| Tooltip::new("Interrupt active turn · Esc").build(w, cx))
                    .child("Not now")
                    .on_click(cx.listener(|s, _, _, cx| s.stop(cx))),
            );
        }

        if primary_allow.is_some() {
            footer_actions = footer_actions.child(
                row()
                    .id(SharedString::from(format!("allow-all-{id}")))
                    .debug_selector(move || format!("allow-all-{id}"))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(colors.corner(6.)))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .tooltip(|w, cx| {
                        Tooltip::new("Auto-approve all permissions in this thread · A").build(w, cx)
                    })
                    .child("Allow all")
                    .on_click(cx.listener(|s, _, _, cx| s.allow_all_for_thread(cx))),
            );
        }

        // Render any extra answers (such as "Always allow") quietly beside the main actions.
        for (i, Answer { id: answer, name, allow }) in permission.answers.iter().enumerate() {
            if primary_allow.as_ref().is_some_and(|(idx, _)| *idx == i)
                || primary_deny.as_ref().is_some_and(|(idx, _)| *idx == i)
            {
                continue;
            }
            let (answer, name, _allow) = (answer.clone(), name.clone(), *allow);
            footer_actions = footer_actions.child(
                row()
                    .id(SharedString::from(format!("answer-{id}-{i}")))
                    .h(px(26.))
                    .px(px(8.))
                    .rounded(px(colors.corner(6.)))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .child(name.clone())
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.answer(id, Some((answer.clone(), name.clone())), cx)
                    })),
            );
        }

        if let Some((allow_idx, allow)) = primary_allow {
            let (answer_id, answer_name) = (allow.id.clone(), allow.name.clone());
            let primary_bg = if high_stakes { colors.amber } else { colors.blue };
            let primary_fg = colors.primary_text;
            let primary_btn = row()
                .id(SharedString::from(format!("answer-{id}-{allow_idx}")))
                .relative()
                .overflow_hidden()
                .h(px(26.))
                .px(px(11.))
                .rounded(px(colors.corner(6.)))
                .bg(rgb(primary_bg))
                .text_color(rgb(primary_fg))
                .text_size(px(crate::theme::scaled_ui(12.)))
                .font_weight(FontWeight::MEDIUM)
                .cursor_pointer()
                .hover(|s| s.opacity(0.92))
                .when(high_stakes && hold_progress > 0.0, |s| {
                    s.child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left_0()
                            .w(relative(hold_progress))
                            .bg(Hsla::from(rgb(primary_fg)).opacity(0.28)),
                    )
                })
                .child(if high_stakes {
                    if is_holding { "Holding…" } else { "Hold to approve" }
                } else {
                    "Approve"
                })
                .tooltip(move |w, cx| {
                    let msg = if high_stakes {
                        "Hold 0.6s to confirm high-stakes action · Y or ↵"
                    } else {
                        "Allow · Y or ↵"
                    };
                    Tooltip::new(msg).build(w, cx)
                })
                .map(|btn| {
                    if high_stakes {
                        btn.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |s, _, _, cx| {
                                s.start_approval_hold(id, answer_id.clone(), answer_name.clone(), cx);
                            }),
                        )
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| s.cancel_approval_hold(cx)),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| s.cancel_approval_hold(cx)),
                        )
                    } else {
                        btn.on_click(cx.listener(move |s, _, _, cx| {
                            s.answer(id, Some((answer_id.clone(), answer_name.clone())), cx)
                        }))
                    }
                });
            footer_actions = footer_actions.child(primary_btn);
        }

        let guardrail_label = guardrail.unwrap_or("Requires approval");
        let footer_row = row()
            .w_full()
            .pt(px(8.))
            .gap(px(8.))
            .items_center()
            .justify_between()
            .flex_wrap()
            .border_t_1()
            .border_color(Hsla::from(rgb(colors.row_border)).opacity(0.75))
            .child(
                row()
                    .gap(px(6.))
                    .items_center()
                    .min_w_0()
                    .child(
                        icon(Glyph::ShieldCheck)
                            .size(px(13.))
                            .flex_shrink_0()
                            .text_color(rgb(if high_stakes { colors.amber } else { colors.quiet })),
                    )
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(if high_stakes {
                                FontWeight::MEDIUM
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(rgb(if high_stakes { colors.amber } else { colors.muted }))
                            .child(guardrail_label),
                    ),
            )
            .child(footer_actions);

        // 4. Frosted Liquid Glass card shell with spring-collapsing footer on confirmation.
        let radius = px(colors.corner(12.));
        let border_col = if is_pending && high_stakes {
            Hsla::from(rgb(colors.amber)).opacity(0.55)
        } else if is_pending {
            Hsla::from(rgb(colors.border)).opacity(0.95)
        } else if is_failed {
            Hsla::from(rgb(colors.red)).opacity(0.45)
        } else if is_done {
            Hsla::from(rgb(colors.green)).opacity(0.35)
        } else {
            Hsla::from(rgb(colors.blue)).opacity(0.45)
        };
        let card_fill = if colors.glass() {
            Hsla::from(rgb(colors.panel)).opacity(0.62)
        } else {
            Hsla::from(rgb(colors.background)).opacity(0.96)
        };

        let card_shell = col()
            .relative()
            .w_full()
            .overflow_hidden()
            .rounded(radius)
            .border_1()
            .border_color(border_col);

        let card_surface = colors
            .frosted(card_shell, card_fill, radius)
            .child(
                col()
                    .relative()
                    .px(px(12.))
                    .py(px(10.))
                    .gap(px(8.))
                    .child(
                        col()
                            .gap(px(2.))
                            .child(
                                div()
                                    .id(SharedString::from(format!("permission-pending-title-{id}")))
                                    .text_size(px(crate::theme::scaled_ui(13.)))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(colors.text))
                                    .when_some(tip_text, |s, tip| {
                                        s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                    })
                                    .child(headline),
                            )
                            .child(
                                div()
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .text_color(rgb(colors.muted))
                                    .line_height(relative(1.4))
                                    .child(summary),
                            ),
                    )
                    .child(timeline)
                    .child(crate::motion::slide_height(
                        SharedString::from(format!("permission-footer-{id}")),
                        is_pending,
                        px(40.),
                        crate::motion::Surface::Accordion,
                        footer_row,
                    )),
            );

        col()
            .my(px(6.))
            .gap(px(5.))
            .child(status_cue)
            .child(card_surface)
    }

    /// The agent's questions: one-of and many-of choices, yes or no, and
    /// typed answers, sent together. Once settled, the answers given.
    pub(super) fn ask_block(&self, window: &Window, colors: Palette, thread: usize, ask: &Ask, cx: &mut Context<Self>) -> Div {
        let id = ask.id;
        // Only the first waiting card takes keys; the cursor shows while it has them.
        let keyed = self.waiting_ask().is_some_and(|(t, a)| t == thread && a.id == id);
        let cursor = self
            .ask_position()
            .filter(|_| keyed && self.ask_focus.is_focused(window))
            .map(|(_, _, q, c)| (q, c));
        let small = px(crate::theme::scaled_ui(12.5));
        match &ask.outcome {
            Some(outcome) => {
                let (summary_text, answers) = match outcome {
                    AskOutcome::Answered(answers) if answers.len() == 1 => {
                        (format!("Answered · {}", collapse_lines(&answers[0].1)), Some(answers))
                    }
                    AskOutcome::Answered(answers) if !answers.is_empty() => {
                        (format!("Answered · {} questions", answers.len()), Some(answers))
                    }
                    AskOutcome::Answered(_) => ("Sent with no answers".to_string(), None),
                    AskOutcome::Skipped => ("Skipped question".to_string(), None),
                    AskOutcome::Dismissed => ("Dismissed question".to_string(), None),
                };
                let expandable = answers.is_some();
                let open = expandable && self.open_asks.contains(&(thread, id));
                let summary_row = row()
                    .id(SharedString::from(format!("ask-settled-{thread}-{id}")))
                    .items_center()
                    .gap_2()
                    .py(px(4.))
                    .text_size(small)
                    .text_color(rgb(colors.muted))
                    .when(expandable, |s| {
                        s.cursor_pointer()
                            .hover(|h| h.text_color(rgb(colors.text)))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if !s.open_asks.remove(&(thread, id)) {
                                    s.open_asks.insert((thread, id));
                                }
                                cx.notify();
                            }))
                    })
                    .child(icon(Glyph::Message).size(px(13.)).text_color(rgb(colors.quiet)))
                    .child(one_line(summary_text, 18.).flex_1().min_w_0())
                    .when(expandable, |s| {
                        s.child(
                            icon(if open { IconName::ChevronDown } else { IconName::ChevronRight })
                                .size(px(12.))
                                .text_color(rgb(colors.quiet)),
                        )
                    });
                return col()
                    .my_1()
                    .child(summary_row)
                    .when(open, |s| {
                        let mut list = col().px_3().py_2().gap(px(8.)).text_size(small);
                        if let Some(answers) = answers {
                            for (name, answer) in answers {
                                list = list.child(div().line_height(relative(1.45)).child(span_pair(colors, name, answer)));
                            }
                        }
                        s.child(card(colors).mb_1().child(list))
                    });
            }
            None => {}
        }
        let pages = ask_question_pages(&ask.questions);
        let page_count = pages.len();
        let stepped = page_count > 1;
        let page_idx = self
            .ask_page
            .get(&(thread, id))
            .copied()
            .unwrap_or(0)
            .min(page_count.saturating_sub(1));
        let active_page: &[usize] = pages.get(page_idx).map(Vec::as_slice).unwrap_or(&[]);

        let header = row()
            .items_center()
            .gap_2()
            .child(row().h(px(20.)).items_center().child(icon(Glyph::Message).text_color(rgb(colors.blue))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.4))
                    .when(stepped, |d| {
                        d.text_size(small)
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.muted))
                            .child(format!("Question {} of {page_count}", page_idx + 1))
                    })
                    .when(!stepped, |d| d.child(ask.message.clone())),
            )
            .when(stepped, |r| {
                let mut pills = row().gap(px(4.)).items_center();
                for (pi, p) in pages.iter().enumerate() {
                    let is_current = pi == page_idx;
                    let answered = page_answered(ask, p, &self.ask_inputs, thread, id, cx);
                    let first_q = p.first().copied().unwrap_or(0);
                    pills = pills.child(
                        row()
                            .id(SharedString::from(format!("ask-step-{thread}-{id}-{pi}")))
                            .h(px(20.))
                            .min_w(px(20.))
                            .px(px(6.))
                            .justify_center()
                            .items_center()
                            .rounded_full()
                            .border_1()
                            .border_color(rgb(if is_current {
                                colors.blue
                            } else if answered {
                                colors.green
                            } else {
                                colors.border
                            }))
                            .bg(if is_current {
                                Hsla::from(rgb(colors.blue_tint)).opacity(0.9)
                            } else if answered {
                                Hsla::from(rgb(colors.green_tint)).opacity(0.6)
                            } else {
                                Hsla::transparent_black()
                            })
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(if is_current {
                                colors.blue
                            } else if answered {
                                colors.green
                            } else {
                                colors.quiet
                            }))
                            .cursor_pointer()
                            .hover(|s| s.border_color(rgb(colors.blue)))
                            .child(format!("{}", pi + 1))
                            .on_click(cx.listener(move |s, _, window, cx| {
                                s.ask_page.insert((thread, id), pi);
                                s.ask_cursor = Some((thread, id, first_q, 0));
                                s.ask_focus.focus(window);
                                cx.notify();
                            })),
                    );
                }
                r.child(pills)
            });

        let mut body = col().px_3().py(px(8.)).gap(px(10.)).child(header);
        let several = ask.questions.len() > 1;
        let next_page_after_pick = (page_idx + 1 < page_count).then(|| {
            let next_pi = page_idx + 1;
            let next_q = pages[next_pi].first().copied().unwrap_or(0);
            (next_pi, next_q)
        });
        for &qi in active_page {
            let q = &ask.questions[qi];
            let field = q.field.clone();
            let picked = ask.picks.get(&q.field).cloned().unwrap_or_default();
            let mut section = col().pl(px(22.)).gap(px(4.));
            let mut heading = row().gap_1().items_start().text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.muted));
            if let Some(title) = &q.title {
                heading = heading.child(div().flex_1().min_w_0().line_height(relative(1.45)).font_weight(FontWeight::MEDIUM).child(title.clone()));
            }
            if q.required {
                heading = heading.child(div().flex_shrink_0().text_color(rgb(colors.quiet)).child("required"));
            }
            section = section.child(heading);
            let choice_kind = matches!(q.kind, QuestionKind::Single(_) | QuestionKind::Multi(_) | QuestionKind::Yes);
            if let Some(prompt) = &q.prompt
                && choice_kind
                && (several || q.title.is_none())
            {
                section = section.child(div().line_height(relative(1.5)).child(prompt.clone()));
            }
            match &q.kind {
                QuestionKind::Single(choices) | QuestionKind::Multi(choices) => {
                    let multi = matches!(q.kind, QuestionKind::Multi(_));
                    for (n, choice) in choices.iter().enumerate() {
                        let on = picked.contains(&choice.value);
                        let here = cursor == Some((qi, n));
                        let (field, value) = (field.clone(), choice.value.clone());
                        let auto_next = (!multi).then_some(next_page_after_pick).flatten();
                        section = section.child(
                            row()
                                .id(SharedString::from(format!("ask-{thread}-{id}-{}-{n}", q.field)))
                                .items_start()
                                .gap_2()
                                .px_2()
                                .py(px(5.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(if on { colors.blue } else { colors.border }))
                                .when(here, |s| s.bg(rgb(colors.hover)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(row().h(px(19.)).child(mark(colors, multi, on)))
                                .child(
                                    col()
                                        .flex_1()
                                        .min_w_0()
                                        .line_height(relative(1.5))
                                        .child(choice.label.clone())
                                        .when_some(choice.description.clone(), |s, d| {
                                            s.child(div().text_size(small).text_color(rgb(colors.muted)).child(d))
                                        }),
                                )
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.ask_focus.focus(window);
                                    s.pick(id, field.clone(), value.clone(), cx);
                                    if let Some((next_pi, next_q)) = auto_next {
                                        s.ask_page.insert((thread, id), next_pi);
                                        s.ask_cursor = Some((thread, id, next_q, 0));
                                    } else {
                                        s.ask_cursor = Some((thread, id, qi, n));
                                    }
                                })),
                        );
                    }
                }
                QuestionKind::Yes => {
                    let mut buttons = row().gap_2();
                    for (n, (value, name)) in [("true", "Yes"), ("false", "No")].into_iter().enumerate() {
                        let on = picked.iter().any(|p| p == value);
                        let here = cursor == Some((qi, n));
                        let field = field.clone();
                        let auto_next = next_page_after_pick;
                        buttons = buttons.child(
                            row()
                                .id(SharedString::from(format!("ask-{thread}-{id}-{}-{value}", q.field)))
                                .h(px(26.))
                                .px(px(10.))
                                .gap_1()
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(if on { colors.blue } else { colors.border }))
                                .text_size(small)
                                .when(here, |s| s.bg(rgb(colors.hover)))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.hover)))
                                .child(mark(colors, false, on))
                                .child(name)
                                .on_click(cx.listener(move |s, _, window, cx| {
                                    s.ask_focus.focus(window);
                                    s.pick(id, field.clone(), value.into(), cx);
                                    if let Some((next_pi, next_q)) = auto_next {
                                        s.ask_page.insert((thread, id), next_pi);
                                        s.ask_cursor = Some((thread, id, next_q, 0));
                                    } else {
                                        s.ask_cursor = Some((thread, id, qi, n));
                                    }
                                })),
                        );
                    }
                    section = section.child(buttons);
                }
                QuestionKind::Text | QuestionKind::Number { .. } => {
                    if let Some(input) = self.ask_inputs.get(&(thread, id, q.field.clone())) {
                        section = section.child(
                            div()
                                .px_2()
                                .py(px(3.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .child(Input::new(input).appearance(false).p_0()),
                        );
                    }
                }
            }
            body = body.child(section);
        }
        if let Some(error) = self.ask_errors.get(&(thread, id)) {
            body = body.child(div().pl(px(22.)).text_size(small).text_color(rgb(colors.red)).child(error.clone()));
        }
        let button = |name: &'static str, primary: bool| {
            row()
                .id(SharedString::from(format!("ask-{thread}-{id}-{name}")))
                .h(px(26.))
                .px(px(10.))
                .rounded(px(8.))
                .text_size(small)
                .cursor_pointer()
                .map(|s| {
                    if primary {
                        s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)).font_weight(FontWeight::MEDIUM).hover(|s| s.opacity(0.9))
                    } else {
                        s.border_1().border_color(rgb(colors.border)).hover(|s| s.bg(rgb(colors.hover)))
                    }
                })
                .child(name)
        };
        let is_last_page = !stepped || page_idx + 1 >= page_count;
        let prev_target = (page_idx > 0).then(|| {
            let prev_pi = page_idx - 1;
            (prev_pi, pages[prev_pi].first().copied().unwrap_or(0))
        });
        body = body.child(
            row()
                .pl(px(22.))
                .gap_2()
                .when_some(prev_target, |r, (prev_pi, prev_q)| {
                    r.child(button("Back", false).on_click(cx.listener(move |s, _, window, cx| {
                        s.ask_page.insert((thread, id), prev_pi);
                        s.ask_cursor = Some((thread, id, prev_q, 0));
                        s.ask_focus.focus(window);
                        cx.notify();
                    })))
                })
                .when(is_last_page, |r| {
                    r.child(button("Submit", true).on_click(cx.listener(move |s, _, _, cx| s.reply(id, false, cx))))
                })
                .when_some((!is_last_page).then_some(next_page_after_pick).flatten(), |r, (next_pi, next_q)| {
                    r.child(button("Next", true).on_click(cx.listener(move |s, _, window, cx| {
                        s.ask_page.insert((thread, id), next_pi);
                        s.ask_cursor = Some((thread, id, next_q, 0));
                        s.ask_focus.focus(window);
                        cx.notify();
                    })))
                })
                .child(button("Skip", false).on_click(cx.listener(move |s, _, _, cx| s.reply(id, true, cx))))
                .when(keyed, |s| {
                    s.child(div().flex_1()).child(label(colors, "↑↓ choose · Space pick · Tab next · ⌘↩ send · Esc skip").text_color(rgb(colors.quiet)))
                }),
        );
        card(colors)
            .my_1()
            .border_color(rgb(colors.blue))
            .when(keyed, |s| s.key_context("Ask").track_focus(&self.ask_focus))
            .child(body)
    }
}

/// Group a question set into step-by-step pages. Each choice question pairs
/// with its immediately following optional "Other" free-form text box on the
/// same page so a 4-question prompt renders as 4 steps instead of 8.
pub(super) fn ask_question_pages(questions: &[crate::agent::Question]) -> Vec<Vec<usize>> {
    let mut pages = Vec::new();
    let mut i = 0;
    while i < questions.len() {
        let mut page = vec![i];
        let is_choice = matches!(
            questions[i].kind,
            QuestionKind::Single(_) | QuestionKind::Multi(_) | QuestionKind::Yes
        );
        if is_choice
            && i + 1 < questions.len()
            && matches!(questions[i + 1].kind, QuestionKind::Text)
            && questions[i + 1]
                .title
                .as_deref()
                .is_some_and(|t| t.trim().eq_ignore_ascii_case("other"))
        {
            page.push(i + 1);
            i += 2;
        } else {
            i += 1;
        }
        pages.push(page);
    }
    pages
}

fn page_answered(
    ask: &Ask,
    page: &[usize],
    inputs: &HashMap<(usize, u64, String), Entity<InputState>>,
    thread: usize,
    ask_id: u64,
    cx: &App,
) -> bool {
    page.iter().any(|&qi| {
        let Some(q) = ask.questions.get(qi) else {
            return false;
        };
        let has_pick = ask.picks.get(&q.field).is_some_and(|p| !p.is_empty());
        let has_text = inputs
            .get(&(thread, ask_id, q.field.clone()))
            .is_some_and(|i| !i.read(cx).value().trim().is_empty());
        has_pick || has_text
    })
}

#[cfg(test)]
mod tests {
    use super::{StepStatus, build_planned_steps};
    use crate::{
        agent::{Answer, FileDiff, Kind, Status},
        model::{Permission, ToolCall},
    };
    use std::path::PathBuf;

    fn sample_permission(title: &str) -> Permission {
        Permission {
            id: 1,
            title: title.into(),
            answers: vec![
                Answer { id: "yes".into(), name: "Allow".into(), allow: true },
                Answer { id: "no".into(), name: "Deny".into(), allow: false },
            ],
            chosen: None,
            tool: "t1".into(),
            requested_at: Some(1_000),
            answered_at: None,
            completed_at: None,
            keep_inline: false,
        }
    }

    #[test]
    fn guardrail_reason_classifies_high_stakes_and_routine_actions() {
        let roots = vec![PathBuf::from("/workspace/app")];
        assert_eq!(sample_permission("Run cargo test").guardrail_reason(None, &roots), None);
        assert_eq!(
            sample_permission("git push --force origin main").guardrail_reason(None, &roots),
            Some("Git force push")
        );
        assert_eq!(
            sample_permission("rm -rf build/").guardrail_reason(None, &roots),
            Some("Destructive shell command")
        );
        let outside_tool = ToolCall {
            id: "t1".into(),
            title: "Edit /etc/hosts".into(),
            kind: Kind::Edit,
            status: Status::Pending,
            diffs: vec![FileDiff {
                path: PathBuf::from("/etc/hosts"),
                old: Some("".into()),
                new: "127.0.0.1 local".into(),
            }],
            output: String::new(),
            locations: vec![],
        };
        assert_eq!(
            sample_permission("Edit file").guardrail_reason(Some(&outside_tool), &roots),
            Some("Writes outside workspace")
        );
    }

    #[test]
    fn planned_steps_split_chained_commands_and_multi_file_diffs() {
        let roots = vec![PathBuf::from("/workspace/app")];
        let perm = sample_permission("Run cargo check && cargo test && git push --force origin dev");
        let steps = build_planned_steps(&perm, None, &roots);
        assert_eq!(steps.len(), 3);
        assert_eq!(steps[0].title, "Build project");
        assert_eq!(steps[1].title, "Run test suite");
        assert_eq!(steps[2].title, "Push commits to remote");

        let diff_tool = ToolCall {
            id: "t1".into(),
            title: "Edit files".into(),
            kind: Kind::Edit,
            status: Status::Done,
            diffs: vec![
                FileDiff {
                    path: PathBuf::from("/workspace/app/src/a.rs"),
                    old: Some("a".into()),
                    new: "b".into(),
                },
                FileDiff {
                    path: PathBuf::from("/workspace/app/src/b.rs"),
                    old: None,
                    new: "c".into(),
                },
            ],
            output: String::new(),
            locations: vec![],
        };
        let mut approved = perm.clone();
        approved.chosen = Some("Allow".into());
        let diff_steps = build_planned_steps(&approved, Some(&diff_tool), &roots);
        assert_eq!(diff_steps.len(), 2);
        assert_eq!(diff_steps[0].title, "Edit a.rs");
        assert_eq!(diff_steps[1].title, "Create b.rs");
        assert!(matches!(diff_steps[0].status, StepStatus::Done));
    }

    #[test]
    fn ask_question_pages_pairs_choices_with_other_input() {
        use crate::agent::{Pick, Question, QuestionKind};
        let choice = |field: &str, title: &str| Question {
            field: field.into(),
            title: Some(title.into()),
            prompt: None,
            required: false,
            kind: QuestionKind::Single(vec![Pick {
                value: "a".into(),
                label: "Option A".into(),
                description: None,
            }]),
        };
        let other = |field: &str| Question {
            field: field.into(),
            title: Some("Other".into()),
            prompt: Some("Optional free-form answer".into()),
            required: false,
            kind: QuestionKind::Text,
        };
        let standalone = Question {
            field: "notes".into(),
            title: Some("Notes".into()),
            prompt: None,
            required: false,
            kind: QuestionKind::Text,
        };
        let qs = vec![
            choice("q1", "First?"),
            other("q1_other"),
            choice("q2", "Second?"),
            other("q2_other"),
            standalone,
        ];
        assert_eq!(
            super::ask_question_pages(&qs),
            vec![vec![0, 1], vec![2, 3], vec![4]]
        );
    }
}
