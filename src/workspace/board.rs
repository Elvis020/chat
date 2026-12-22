//! Per-project Jira/Kanban board view.
//!
//! Renders inside the center workspace pane (keeping both left and right
//! sidebars collapsible and intact). Four stages are separated by clean
//! vertical hairlines rather than heavy boxed columns.

use super::ui::*;
use super::*;
use crate::agent::Status as ToolStatus;
use crate::board::{BoardColumn, BoardTask, TaskRunMode};
use crate::icons::Glyph;
use gpui_component::input::{Input, InputState};
use gpui_component::{IconName, Sizable};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum BoardFilter {
    #[default]
    All,
    Worktree,
    NeedsReview,
}

impl BoardFilter {
    const ALL: [Self; 3] = [Self::All, Self::Worktree, Self::NeedsReview];

    const fn label(self) -> &'static str {
        match self {
            Self::All => "All",
            Self::Worktree => "Worktree",
            Self::NeedsReview => "Needs Review",
        }
    }
}

#[derive(Clone)]
struct DraggedBoardTask {
    task_id: u64,
    key: SharedString,
    title: SharedString,
}

impl Render for DraggedBoardTask {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        col()
            .w(px(248.))
            .px_3()
            .py(px(9.))
            .gap(px(4.))
            .rounded(px(colors.corner(10.)))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.blue))
            .shadow_lg()
            .child(
                div()
                    .font_family(crate::theme::mono())
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.muted))
                    .child(self.key.clone()),
            )
            .child(
                div()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text))
                    .truncate()
                    .child(self.title.clone()),
            )
    }
}

pub(super) struct BoardUi {
    pub(super) open: bool,
    pub(super) filter: BoardFilter,
    pub(super) selected_task: Option<u64>,
    pub(super) adding: bool,
    pub(super) new_title: Entity<InputState>,
    pub(super) new_prompt: Entity<InputState>,
    pub(super) new_column: BoardColumn,
    pub(super) new_mode: TaskRunMode,
    pub(super) drawer_title: Entity<InputState>,
    pub(super) drawer_prompt: Entity<InputState>,
    pub(super) drawer_column: BoardColumn,
    pub(super) drawer_mode: TaskRunMode,
    scroll: ScrollHandle,
}

impl BoardUi {
    pub(super) fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let new_title = cx.new(|cx| InputState::new(window, cx).placeholder("What needs to get done?"));
        let new_prompt = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("Context, constraints, or steps for the agent…")
        });
        let drawer_title = cx.new(|cx| InputState::new(window, cx).placeholder("Task title…"));
        let drawer_prompt = cx.new(|cx| {
            InputState::new(window, cx)
                .multi_line(true)
                .placeholder("Prompt / plan…")
        });
        Self {
            open: false,
            filter: BoardFilter::All,
            selected_task: None,
            adding: false,
            new_title,
            new_prompt,
            new_column: BoardColumn::Todo,
            new_mode: TaskRunMode::Normal,
            drawer_title,
            drawer_prompt,
            drawer_column: BoardColumn::Todo,
            drawer_mode: TaskRunMode::Normal,
            scroll: ScrollHandle::new(),
        }
    }
}

struct LiveCardMeta {
    thread_index: Option<usize>,
    agent_name: Option<String>,
    state: Option<ThreadState>,
    elapsed_sec: Option<u64>,
    active_step: Option<String>,
    step_count: usize,
    failed_steps: usize,
    plan_done: usize,
    plan_total: usize,
    tokens_used: Option<u64>,
    context_size: Option<u64>,
    total_tokens: Option<u64>,
    cache_pct: Option<u64>,
    cost: Option<(f64, String)>,
    files: Vec<(String, usize, usize)>,
    shadow_failed: bool,
    shadow_passed: bool,
}

impl Workspace {
    pub(super) fn board_open(&self) -> bool {
        self.board_ui.open
    }

    pub(super) fn toggle_board(&mut self, cx: &mut Context<Self>) {
        if self.board_ui.open {
            self.board_ui.open = false;
            self.board_ui.selected_task = None;
            self.board_ui.adding = false;
        } else {
            self.close_dashboard(cx);
            self.board_ui.open = true;
        }
        cx.notify();
    }

    pub(super) fn close_board(&mut self, cx: &mut Context<Self>) {
        if self.board_ui.open {
            self.board_ui.open = false;
            self.board_ui.selected_task = None;
            self.board_ui.adding = false;
            cx.notify();
        }
    }

    pub(super) fn close_board_overlay(&mut self, cx: &mut Context<Self>) -> bool {
        if self.board_ui.adding {
            self.board_ui.adding = false;
            cx.notify();
            return true;
        }
        if self.board_ui.selected_task.take().is_some() {
            cx.notify();
            return true;
        }
        false
    }

    pub(super) fn project_board_key(&self, proj_idx: usize) -> (PathBuf, String) {
        let Some(project) = self.projects.get(proj_idx) else {
            return (PathBuf::from("__project__/default"), "Project".to_string());
        };
        let key = crate::board::project_key(
            project.roots().first().map(PathBuf::as_path),
            &project.name,
        );
        (key, project.name.to_string())
    }

    pub(super) fn current_project_board_count(&self) -> usize {
        let (key, _) = self.project_board_key(self.project);
        self.board_store.task_count(&key)
    }

    fn save_board(&self) {
        let _ = self.board_store.save();
    }

    pub(super) fn sync_board_for_thread(&mut self, proj_idx: usize, thread_idx: usize) {
        let (key, _) = self.project_board_key(proj_idx);
        let Some((thread_id, stored_id, state)) = self
            .projects
            .get(proj_idx)
            .and_then(|p| p.threads.get(thread_idx))
            .map(|t| (t.id, t.stored, t.state))
        else {
            return;
        };
        if self
            .board_store
            .sync_thread_state(&key, thread_id, stored_id, state)
        {
            self.save_board();
        }
    }

    pub(super) fn pin_thread_to_board(
        &mut self,
        proj_idx: usize,
        thread_idx: usize,
        cx: &mut Context<Self>,
    ) {
        let (key, project_name) = self.project_board_key(proj_idx);
        let Some((thread_id, stored_id, title, prompt, state)) = self
            .projects
            .get(proj_idx)
            .and_then(|p| p.threads.get(thread_idx))
            .map(|t| {
                let first_user = t
                    .blocks
                    .iter()
                    .find_map(|b| match b {
                        Block::User(msg) if !msg.text.trim().is_empty() => {
                            Some(msg.text.to_string())
                        }
                        _ => None,
                    })
                    .unwrap_or_else(|| t.title.to_string());
                (t.id, t.stored, t.title.to_string(), first_user, t.state)
            })
        else {
            return;
        };
        let _ = self.board_store.pin_thread(
            &key,
            &project_name,
            thread_id,
            stored_id,
            title,
            prompt,
            state,
        );
        self.save_board();
        cx.notify();
    }

    fn open_board_new_task(
        &mut self,
        column: BoardColumn,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.board_ui.selected_task = None;
        self.board_ui.adding = true;
        self.board_ui.new_column = column;
        self.board_ui.new_mode = TaskRunMode::Normal;
        self.board_ui.new_title.update(cx, |input, cx| {
            input.set_value("", window, cx);
            input.focus(window, cx);
        });
        self.board_ui.new_prompt.update(cx, |input, cx| {
            input.set_value("", window, cx);
        });
        cx.notify();
    }

    fn submit_board_new_task(&mut self, cx: &mut Context<Self>) {
        let title = self.board_ui.new_title.read(cx).value().trim().to_string();
        if title.is_empty() {
            return;
        }
        let prompt = self.board_ui.new_prompt.read(cx).value().trim().to_string();
        let target_col = self.board_ui.new_column;
        let mode = self.board_ui.new_mode;
        let (key, project_name) = self.project_board_key(self.project);
        let task = self.board_store.add_task(
            &key,
            &project_name,
            title,
            prompt,
            BoardColumn::Todo,
            mode,
        );
        self.board_ui.adding = false;
        self.save_board();
        if target_col == BoardColumn::InProgress {
            self.start_board_task(task.id, cx);
        } else if target_col != BoardColumn::Todo {
            self.board_store.move_task(&key, task.id, target_col);
            self.save_board();
        }
        cx.notify();
    }

    fn open_board_drawer(&mut self, task_id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let (key, _) = self.project_board_key(self.project);
        let Some(task) = self.board_store.get_task(&key, task_id).cloned() else {
            return;
        };
        self.board_ui.adding = false;
        self.board_ui.selected_task = Some(task_id);
        self.board_ui.drawer_column = task.column;
        self.board_ui.drawer_mode = task.mode;
        self.board_ui.drawer_title.update(cx, |input, cx| {
            input.set_value(task.title.clone(), window, cx);
        });
        self.board_ui.drawer_prompt.update(cx, |input, cx| {
            input.set_value(task.prompt.clone(), window, cx);
        });
        cx.notify();
    }

    fn save_board_drawer(&mut self, cx: &mut Context<Self>) {
        let Some(task_id) = self.board_ui.selected_task else {
            return;
        };
        let (key, _) = self.project_board_key(self.project);
        let title = self.board_ui.drawer_title.read(cx).value().to_string();
        let prompt = self.board_ui.drawer_prompt.read(cx).value().to_string();
        let col = self.board_ui.drawer_column;
        let mode = self.board_ui.drawer_mode;
        let was_col = self.board_store.get_task(&key, task_id).map(|t| t.column);
        let has_thread = self
            .board_store
            .get_task(&key, task_id)
            .is_some_and(BoardTask::has_linked_thread);
        self.board_store
            .update_task(&key, task_id, title, prompt, col, mode);
        self.save_board();
        self.board_ui.selected_task = None;
        if col == BoardColumn::InProgress && was_col != Some(BoardColumn::InProgress) && !has_thread
        {
            self.start_board_task(task_id, cx);
        }
        cx.notify();
    }

    fn delete_board_task(&mut self, task_id: u64, cx: &mut Context<Self>) {
        let (key, _) = self.project_board_key(self.project);
        if self.board_store.delete_task(&key, task_id) {
            if self.board_ui.selected_task == Some(task_id) {
                self.board_ui.selected_task = None;
            }
            self.save_board();
            cx.notify();
        }
    }

    fn move_board_task(&mut self, task_id: u64, target_col: BoardColumn, cx: &mut Context<Self>) {
        let (key, _) = self.project_board_key(self.project);
        let Some(task) = self.board_store.get_task(&key, task_id).cloned() else {
            return;
        };
        if task.column == target_col {
            return;
        }
        if target_col == BoardColumn::InProgress && !task.has_linked_thread() {
            self.start_board_task(task_id, cx);
            return;
        }
        if self.board_store.move_task(&key, task_id, target_col) {
            self.save_board();
            cx.notify();
        }
    }

    fn start_board_task(&mut self, task_id: u64, cx: &mut Context<Self>) {
        let proj_idx = self.project;
        let (key, _) = self.project_board_key(proj_idx);
        let Some(task) = self.board_store.get_task(&key, task_id).cloned() else {
            return;
        };
        if task.has_linked_thread() {
            self.board_store
                .move_task(&key, task_id, BoardColumn::InProgress);
            self.save_board();
            self.open_board_task_in_chat(task_id, cx);
            return;
        }

        let agent = self.current_thread().map(|t| t.agent).unwrap_or(0);
        let disabled_skills = self
            .projects
            .get(proj_idx)
            .map(|p| {
                p.roots()
                    .iter()
                    .flat_map(|r| self.settings.disabled_skills_for(r))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        let picks = self.current_thread().map(|t| t.current_picks());

        let fresh_index =
            self.prepare_fresh_thread(proj_idx, agent, disabled_skills, picks, true, cx);
        let Some((thread_id, stored_id)) = self
            .projects
            .get_mut(proj_idx)
            .and_then(|p| p.threads.get_mut(fresh_index))
            .map(|t| {
                t.title = SharedString::from(task.title.clone());
                (t.id, t.stored)
            })
        else {
            return;
        };

        self.board_store
            .link_thread(&key, task_id, thread_id, stored_id);
        self.board_store
            .move_task(&key, task_id, BoardColumn::InProgress);
        self.save_board();

        let prompt_body = if task.prompt.trim().is_empty() {
            task.title.clone()
        } else {
            task.prompt.clone()
        };

        match task.mode {
            TaskRunMode::Normal => {
                self.send_prompt_on_thread(
                    proj_idx,
                    fresh_index,
                    task.title.clone(),
                    prompt_body,
                    cx,
                );
            }
            TaskRunMode::Worktree => {
                let wt_prompt = format!(
                    "Work in an isolated git worktree for this task ({}) before editing files.\n\n{}",
                    task.key, prompt_body
                );
                self.send_prompt_on_thread(
                    proj_idx,
                    fresh_index,
                    format!("{} · Worktree", task.title),
                    wt_prompt,
                    cx,
                );
            }
            TaskRunMode::Scout => {
                let root = self
                    .projects
                    .get(proj_idx)
                    .and_then(|p| p.roots().first().cloned());
                let scout_prompt =
                    crate::pipeline::build_scout_prompt(&prompt_body, root.as_deref());
                self.pending_surgeon.insert(thread_id, prompt_body);
                self.send_prompt_on_thread(
                    proj_idx,
                    fresh_index,
                    format!("Scout: {}", task.title),
                    scout_prompt,
                    cx,
                );
            }
            TaskRunMode::Race => {
                self.select_thread(fresh_index, cx);
                self.start_worktree_race(prompt_body, cx);
            }
        }
        cx.notify();
    }

    fn open_board_task_in_chat(&mut self, task_id: u64, cx: &mut Context<Self>) {
        let proj_idx = self.project;
        let (key, _) = self.project_board_key(proj_idx);
        let Some(task) = self.board_store.get_task(&key, task_id).cloned() else {
            return;
        };
        let thread_idx = self.projects.get(proj_idx).and_then(|p| {
            p.threads
                .iter()
                .position(|t| task.matches_thread(t.id, t.stored))
        });
        if let Some(idx) = thread_idx {
            self.board_ui.open = false;
            self.board_ui.selected_task = None;
            self.board_ui.adding = false;
            self.select_thread(idx, cx);
            self.active = 0;
            cx.notify();
        }
    }

    fn live_meta_for(&self, task: &BoardTask) -> LiveCardMeta {
        let project = self.current_project();
        let found = project
            .threads
            .iter()
            .enumerate()
            .find(|(_, t)| task.matches_thread(t.id, t.stored));
        let Some((idx, thread)) = found else {
            return LiveCardMeta {
                thread_index: None,
                agent_name: None,
                state: None,
                elapsed_sec: None,
                active_step: None,
                step_count: 0,
                failed_steps: 0,
                plan_done: 0,
                plan_total: 0,
                tokens_used: None,
                context_size: None,
                total_tokens: None,
                cache_pct: None,
                cost: None,
                files: Vec::new(),
                shadow_failed: false,
                shadow_passed: false,
            };
        };

        let agent_name = self
            .settings
            .agents
            .get(thread.agent)
            .map(|a| a.name.clone());

        let elapsed_sec = thread
            .active_turn_worked_ms()
            .map(|ms| ms / 1000)
            .or_else(|| {
                thread.turn_began.map(|began| {
                    crate::model::now_ms().saturating_sub(began) as u64 / 1000
                })
            });

        // Inspect tools in the current/latest turn for step count, failures, and live active step.
        let turn_start = thread.active_turn_start().unwrap_or(0);
        let mut step_count = 0usize;
        let mut failed_steps = 0usize;
        let mut active_step: Option<String> = None;
        for block in thread.blocks.iter().skip(turn_start) {
            if let Block::Tool(tc) = block {
                step_count += 1;
                if matches!(tc.status, ToolStatus::Failed) {
                    failed_steps += 1;
                }
                if !tc.title.trim().is_empty() {
                    active_step = Some(tc.title.trim().to_string());
                }
            }
        }

        let plan_total = thread.plan.len();
        let plan_done = thread
            .plan
            .iter()
            .filter(|(s, _)| matches!(s, crate::agent::Step::Done))
            .count();

        let (tokens_used, context_size) = match thread.usage {
            Some((u, s)) if u > 0 => (Some(u), (s > 0).then_some(s)),
            _ => (None, None),
        };

        // Aggregate session tokens and cache hit ratio across recorded turns.
        let mut agg = crate::agent::Tokens::default();
        for rec in thread.turn_history.iter().chain(thread.finished.iter()) {
            agg.add(&rec.tokens);
        }
        let total_tokens = (agg.total() > 0).then_some(agg.total());
        let cache_denom = agg.input + agg.cache_read + agg.cache_write;
        let cache_pct = (cache_denom > 0 && agg.cache_read > 0)
            .then_some((agg.cache_read * 100) / cache_denom);

        let cost = thread
            .cost
            .as_ref()
            .filter(|(v, _)| *v > 0.0005)
            .cloned();

        let files = thread
            .turn_diffs
            .last()
            .map(|d| {
                d.files
                    .iter()
                    .take(2)
                    .map(|f| {
                        let name = f
                            .path
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                            .unwrap_or_else(|| f.path.display().to_string());
                        (name, f.adds as usize, f.dels as usize)
                    })
                    .collect()
            })
            .unwrap_or_default();

        let (shadow_passed, shadow_failed) = match self.shadow_results.get(&thread.id) {
            Some(res) => match res.status {
                crate::shadow_verifier::ShadowVerifyStatus::Passed => (true, false),
                crate::shadow_verifier::ShadowVerifyStatus::Failed { .. } => (false, true),
            },
            None => (false, false),
        };

        LiveCardMeta {
            thread_index: Some(idx),
            agent_name,
            state: Some(thread.state),
            elapsed_sec,
            active_step,
            step_count,
            failed_steps,
            plan_done,
            plan_total,
            tokens_used,
            context_size,
            total_tokens,
            cache_pct,
            cost,
            files,
            shadow_failed,
            shadow_passed,
        }
    }

    fn format_elapsed(sec: u64) -> String {
        if sec < 60 {
            format!("{sec}s")
        } else {
            format!("{}m {:02}s", sec / 60, sec % 60)
        }
    }

    fn format_cost(amount: f64, currency: &str) -> String {
        let sym = if currency.eq_ignore_ascii_case("usd") || currency == "$" {
            "$"
        } else {
            ""
        };
        if amount < 0.01 {
            format!("{sym}{amount:.3}")
        } else {
            format!("{sym}{amount:.2}")
        }
    }

    pub(super) fn board_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let (proj_key, proj_name) = self.project_board_key(self.project);
        let all_tasks = self.board_store.tasks_for(&proj_key);

        let filtered: Vec<&BoardTask> = all_tasks
            .iter()
            .filter(|t| match self.board_ui.filter {
                BoardFilter::All => true,
                BoardFilter::Worktree => {
                    matches!(t.mode, TaskRunMode::Worktree | TaskRunMode::Race)
                }
                BoardFilter::NeedsReview => {
                    t.column == BoardColumn::InReview
                        || self
                            .live_meta_for(t)
                            .state
                            .is_some_and(|s| matches!(s, ThreadState::Waiting | ThreadState::Failed))
                }
            })
            .collect();

        // Clean minimal header: project title + quiet count, recessed filter segment, one primary CTA.
        let header = row()
            .w_full()
            .h(px(46.))
            .px_4()
            .gap_3()
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .bg(colors.pane_bg())
            .child(
                row()
                    .gap(px(8.))
                    .min_w_0()
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(crate::theme::scaled_ui(13.5)))
                            .text_color(rgb(colors.text))
                            .truncate()
                            .child(format!("{proj_name} Board")),
                    )
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .text_color(rgb(colors.quiet))
                            .child(format!("{}", filtered.len())),
                    ),
            )
            .child(div().flex_1())
            // Single recessed segmented filter track (Family Values: simplicity, zero visual clutter)
            .child(
                row()
                    .p(px(2.))
                    .gap(px(2.))
                    .rounded(px(colors.corner(7.)))
                    .bg(rgb(colors.background))
                    .children(BoardFilter::ALL.into_iter().map(|f| {
                        let active = self.board_ui.filter == f;
                        div()
                            .id(("board-filter", f as usize))
                            .px(px(9.))
                            .py(px(3.))
                            .rounded(px(colors.corner(5.)))
                            .when(active, |s| {
                                s.bg(rgb(colors.panel))
                                    .text_color(rgb(colors.text))
                                    .font_weight(FontWeight::MEDIUM)
                            })
                            .when(!active, |s| {
                                s.text_color(rgb(colors.muted))
                                    .hover(|h| h.text_color(rgb(colors.text)))
                            })
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .cursor_pointer()
                            .on_click(cx.listener(move |s, _, _, cx| {
                                s.board_ui.filter = f;
                                cx.notify();
                            }))
                            .child(f.label())
                    })),
            )
            // Single primary action
            .child(
                row()
                    .id("board-new-task-btn")
                    .gap(px(5.))
                    .px(px(11.))
                    .py(px(5.))
                    .rounded(px(colors.corner(7.)))
                    .bg(rgb(colors.blue))
                    .text_color(rgb(colors.primary_text))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .hover(|s| s.opacity(0.9))
                    .on_click(cx.listener(|s, _, window, cx| {
                        s.open_board_new_task(BoardColumn::Todo, window, cx);
                    }))
                    .child(
                        icon(IconName::Plus)
                            .size(px(12.))
                            .text_color(rgb(colors.primary_text)),
                    )
                    .child("New Task"),
            );

        // 4 open vertical stages separated strictly by subtle 1px vertical hairlines (no boxed columns).
        let stages = div()
            .id("board-stages")
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .w_full()
            .overflow_x_scroll()
            .track_scroll(&self.board_ui.scroll)
            .children(BoardColumn::ALL.into_iter().enumerate().map(|(idx, col_kind)| {
                let col_tasks: Vec<&BoardTask> = filtered
                    .iter()
                    .copied()
                    .filter(|t| t.column == col_kind)
                    .collect();
                let show_divider = idx + 1 < BoardColumn::ALL.len();
                self.render_board_stage(col_kind, &col_tasks, show_divider, colors, cx)
            }));

        let mut root = col()
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(colors.pane_bg())
            .child(header)
            .child(stages);

        if let Some(selected_id) = self.board_ui.selected_task {
            if let Some(task) = self.board_store.get_task(&proj_key, selected_id).cloned() {
                root = root.child(self.render_board_drawer(&task, colors, cx));
            }
        }

        if self.board_ui.adding {
            root = root.child(self.render_new_task_modal(&proj_name, colors, cx));
        }

        root.into_any_element()
    }

    fn render_board_stage(
        &self,
        col_kind: BoardColumn,
        tasks: &[&BoardTask],
        show_right_divider: bool,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let dot_color = match col_kind {
            BoardColumn::Todo => colors.muted,
            BoardColumn::InProgress => colors.amber,
            BoardColumn::InReview => colors.blue,
            BoardColumn::Done => colors.green,
        };

        let mut total_add = 0usize;
        let mut total_del = 0usize;
        for t in tasks {
            let meta = self.live_meta_for(t);
            for (_, a, d) in meta.files {
                total_add += a;
                total_del += d;
            }
        }

        let stage_header = row()
            .w_full()
            .justify_between()
            .px(px(14.))
            .py(px(10.))
            .child(
                row()
                    .gap(px(7.))
                    .child(div().size(px(7.)).rounded_full().bg(rgb(dot_color)))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.text))
                            .child(col_kind.label()),
                    )
                    .child(
                        div()
                            .font_family(crate::theme::mono())
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(colors.quiet))
                            .child(tasks.len().to_string()),
                    ),
            )
            .child(
                row()
                    .gap(px(6.))
                    .when(total_add > 0 || total_del > 0, |r| {
                        r.child(
                            row()
                                .gap(px(4.))
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .child(
                                    div()
                                        .text_color(rgb(colors.green))
                                        .child(format!("+{total_add}")),
                                )
                                .when(total_del > 0, |r| {
                                    r.child(
                                        div()
                                            .text_color(rgb(colors.red))
                                            .child(format!("-{total_del}")),
                                    )
                                }),
                        )
                    })
                    .child(
                        row()
                            .id(("board-col-add", col_kind as usize))
                            .size(px(20.))
                            .justify_center()
                            .rounded(px(colors.corner(5.)))
                            .text_color(rgb(colors.quiet))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .on_click(cx.listener(move |s, _, window, cx| {
                                let target = if col_kind == BoardColumn::InProgress {
                                    BoardColumn::InProgress
                                } else {
                                    BoardColumn::Todo
                                };
                                s.open_board_new_task(target, window, cx);
                            }))
                            .child(icon(IconName::Plus).size(px(12.))),
                    ),
            );

        let empty_hint = match col_kind {
            BoardColumn::Todo => "Plan a task",
            BoardColumn::InProgress => "Drag here to start",
            BoardColumn::InReview => "Finished runs appear here",
            BoardColumn::Done => "Completed work",
        };

        let cards_body = if tasks.is_empty() {
            col()
                .w_full()
                .px(px(14.))
                .pt(px(8.))
                .gap_2()
                .when(col_kind == BoardColumn::Todo, |c| {
                    c.child(
                        row()
                            .id("board-empty-add-todo")
                            .gap(px(6.))
                            .px(px(10.))
                            .py(px(8.))
                            .rounded(px(colors.corner(8.)))
                            .text_size(px(crate::theme::scaled_ui(12.)))
                            .text_color(rgb(colors.muted))
                            .cursor_pointer()
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .on_click(cx.listener(|s, _, window, cx| {
                                s.open_board_new_task(BoardColumn::Todo, window, cx);
                            }))
                            .child(icon(IconName::Plus).size(px(12.)))
                            .child("Add a task"),
                    )
                })
                .when(col_kind != BoardColumn::Todo, |c| {
                    c.child(
                        div()
                            .px(px(4.))
                            .py(px(6.))
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .text_color(rgb(colors.quiet))
                            .child(empty_hint),
                    )
                })
                .into_any_element()
        } else {
            col()
                .id(("board-col-scroll", col_kind as usize))
                .w_full()
                .flex_1()
                .min_h_0()
                .px(px(12.))
                .pb_4()
                .gap(px(10.))
                .overflow_y_scroll()
                .children(
                    tasks
                        .iter()
                        .map(|t| self.render_board_card(t, colors, cx)),
                )
                .into_any_element()
        };

        col()
            .id(("board-col", col_kind as usize))
            .flex_1()
            .min_w(px(195.))
            .h_full()
            .when(show_right_divider, |c| {
                c.border_r_1().border_color(rgb(colors.row_border))
            })
            .drag_over::<DraggedBoardTask>(move |style, _, _, _| style.bg(rgb(colors.selected)))
            .on_drop(cx.listener(move |s, dragged: &DraggedBoardTask, _, cx| {
                s.move_board_task(dragged.task_id, col_kind, cx);
            }))
            .child(stage_header)
            .child(cards_body)
            .into_any_element()
    }

    fn render_board_card(
        &self,
        task: &BoardTask,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let meta = self.live_meta_for(task);
        let task_id = task.id;
        let selected = self.board_ui.selected_task == Some(task_id);
        let is_running = meta.state == Some(ThreadState::Running);
        let is_waiting = meta.state == Some(ThreadState::Waiting);
        let is_failed = meta.state == Some(ThreadState::Failed) || meta.shadow_failed;
        let has_thread = meta.thread_index.is_some();

        let mode_color = match task.mode {
            TaskRunMode::Normal => colors.quiet,
            TaskRunMode::Worktree => colors.blue,
            TaskRunMode::Scout => colors.green,
            TaskRunMode::Race => colors.amber,
        };

        // Compact live telemetry string (tokens · cache % · context % · cost)
        let mut telemetry_parts: Vec<String> = Vec::new();
        if let Some(used) = meta.tokens_used {
            if let Some(size) = meta.context_size {
                let pct = ((used as f64 / size as f64) * 100.0).round() as u64;
                telemetry_parts.push(format!("{} · {pct}% ctx", super::dashboard::fmt_tokens(used)));
            } else {
                telemetry_parts.push(format!("{} tok", super::dashboard::fmt_tokens(used)));
            }
        } else if let Some(total) = meta.total_tokens {
            telemetry_parts.push(format!("{} tok", super::dashboard::fmt_tokens(total)));
        }
        if let Some(cache) = meta.cache_pct {
            telemetry_parts.push(format!("{cache}% cached"));
        }
        if let Some((amount, ref cur)) = meta.cost {
            telemetry_parts.push(Self::format_cost(amount, cur));
        }

        let live_step_label = if is_running {
            meta.active_step
                .clone()
                .unwrap_or_else(|| "Working…".to_string())
        } else if is_waiting {
            "Waiting for approval or reply".to_string()
        } else if is_failed {
            "Verification failed".to_string()
        } else if meta.shadow_passed && task.column == BoardColumn::InReview {
            "Checks passed · ready to review".to_string()
        } else {
            String::new()
        };

        let dragged = DraggedBoardTask {
            task_id,
            key: SharedString::from(task.key.clone()),
            title: SharedString::from(task.title.clone()),
        };

        col()
            .id(("board-card", task_id as usize))
            .w_full()
            .p(px(12.))
            .gap(px(8.))
            .rounded(px(colors.corner(10.)))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(if selected {
                colors.blue
            } else if is_running {
                colors.amber
            } else {
                colors.row_border
            }))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(colors.border)))
            .on_drag(dragged, |d, _, _, cx| cx.new(|_| d.clone()))
            .on_click(cx.listener(move |s, _, window, cx| {
                s.open_board_drawer(task_id, window, cx);
            }))
            // Top micro-row: Key + Agent + non-Normal mode badge
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .gap_2()
                    .child(
                        row()
                            .gap(px(6.))
                            .min_w_0()
                            .child(
                                div()
                                    .font_family(crate::theme::mono())
                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                    .text_color(rgb(colors.muted))
                                    .child(task.key.clone()),
                            )
                            .when_some(meta.agent_name.clone(), |r, name| {
                                r.child(
                                    div()
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.quiet))
                                        .truncate()
                                        .child(format!("· {name}")),
                                )
                            }),
                    )
                    .when(task.mode != TaskRunMode::Normal, |r| {
                        r.child(
                            div()
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(colors.corner(5.)))
                                .bg(rgb(colors.background))
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(mode_color))
                                .child(task.mode.label()),
                        )
                    }),
            )
            // Card Title
            .child(
                div()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(colors.text))
                    .line_height(px(18.))
                    .child(task.title.clone()),
            )
            // Live working activity strip (shown while running, waiting, or check status)
            .when(!live_step_label.is_empty(), |c| {
                let tone = if is_running {
                    colors.amber
                } else if is_failed {
                    colors.red
                } else if is_waiting {
                    colors.amber
                } else {
                    colors.green
                };
                c.child(
                    col()
                        .w_full()
                        .px(px(8.))
                        .py(px(6.))
                        .gap(px(4.))
                        .rounded(px(colors.corner(7.)))
                        .bg(rgb(colors.background))
                        .child(
                            row()
                                .w_full()
                                .justify_between()
                                .gap_2()
                                .child(
                                    row()
                                        .gap(px(6.))
                                        .min_w_0()
                                        .when(is_running, |r| r.child(spinner(colors)))
                                        .when(!is_running, |r| {
                                            r.child(div().size(px(6.)).rounded_full().bg(rgb(tone)))
                                        })
                                        .child(
                                            div()
                                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                                .text_color(rgb(colors.text))
                                                .truncate()
                                                .child(live_step_label),
                                        ),
                                )
                                .when_some(meta.elapsed_sec.filter(|_| is_running), |r, sec| {
                                    r.child(
                                        div()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(10.5)))
                                            .text_color(rgb(colors.muted))
                                            .flex_shrink_0()
                                            .child(Self::format_elapsed(sec)),
                                    )
                                }),
                        )
                        .when(meta.step_count > 0 || meta.plan_total > 0, |col_box| {
                            col_box.child(
                                row()
                                    .gap(px(8.))
                                    .font_family(crate::theme::mono())
                                    .text_size(px(crate::theme::scaled_ui(10.5)))
                                    .text_color(rgb(colors.quiet))
                                    .when(meta.step_count > 0, |r| {
                                        r.child(format!(
                                            "{} step{}",
                                            meta.step_count,
                                            if meta.step_count == 1 { "" } else { "s" }
                                        ))
                                    })
                                    .when(meta.failed_steps > 0, |r| {
                                        r.child(
                                            div()
                                                .text_color(rgb(colors.red))
                                                .child(format!("{} failed", meta.failed_steps)),
                                        )
                                    })
                                    .when(meta.plan_total > 0, |r| {
                                        r.child(format!(
                                            "plan {}/{}",
                                            meta.plan_done, meta.plan_total
                                        ))
                                    }),
                            )
                        }),
                )
            })
            // Token / Cache / Context / Cost telemetry row
            .when(!telemetry_parts.is_empty(), |c| {
                c.child(
                    div()
                        .font_family(crate::theme::mono())
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(rgb(colors.muted))
                        .truncate()
                        .child(telemetry_parts.join(" · ")),
                )
            })
            // Changed files pills
            .when(!meta.files.is_empty(), |c| {
                c.child(
                    row()
                        .flex_wrap()
                        .gap(px(4.))
                        .children(meta.files.into_iter().map(|(name, add, del)| {
                            row()
                                .gap(px(4.))
                                .px(px(6.))
                                .py(px(2.))
                                .rounded(px(colors.corner(5.)))
                                .bg(rgb(colors.background))
                                .font_family(crate::theme::mono())
                                .text_size(px(crate::theme::scaled_ui(10.5)))
                                .child(div().text_color(rgb(colors.muted)).child(name))
                                .child(div().text_color(rgb(colors.green)).child(format!("+{add}")))
                                .when(del > 0, |r| {
                                    r.child(
                                        div()
                                            .text_color(rgb(colors.red))
                                            .child(format!("-{del}")),
                                    )
                                })
                        })),
                )
            })
            // Footer: subtle stage nudge + single clear action
            .child(
                row()
                    .w_full()
                    .justify_between()
                    .pt(px(6.))
                    .border_t_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        row()
                            .gap(px(2.))
                            .when_some(task.column.prev(), |r, prev_col| {
                                r.child(
                                    div()
                                        .id(("board-prev", task_id as usize))
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(colors.corner(5.)))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.quiet))
                                        .hover(|s| {
                                            s.bg(rgb(colors.hover)).text_color(rgb(colors.text))
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            cx.stop_propagation();
                                            s.move_board_task(task_id, prev_col, cx);
                                        }))
                                        .child("←"),
                                )
                            })
                            .when_some(task.column.next(), |r, next_col| {
                                r.child(
                                    div()
                                        .id(("board-next", task_id as usize))
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(colors.corner(5.)))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.quiet))
                                        .hover(|s| {
                                            s.bg(rgb(colors.hover)).text_color(rgb(colors.text))
                                        })
                                        .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                            cx.stop_propagation()
                                        })
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            cx.stop_propagation();
                                            s.move_board_task(task_id, next_col, cx);
                                        }))
                                        .child("→"),
                                )
                            }),
                    )
                    .child(if has_thread {
                        row()
                            .id(("board-open-chat", task_id as usize))
                            .gap(px(4.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(colors.corner(5.)))
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.blue))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.open_board_task_in_chat(task_id, cx);
                            }))
                            .child("Open in Chat →")
                            .into_any_element()
                    } else {
                        row()
                            .id(("board-start", task_id as usize))
                            .gap(px(4.))
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(colors.corner(5.)))
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.green))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                            .on_click(cx.listener(move |s, _, _, cx| {
                                cx.stop_propagation();
                                s.start_board_task(task_id, cx);
                            }))
                            .child(icon(Glyph::Play).size(px(11.)).text_color(rgb(colors.green)))
                            .child("Start")
                            .into_any_element()
                    }),
            )
            .into_any_element()
    }

    fn render_board_drawer(
        &self,
        task: &BoardTask,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let task_id = task.id;
        let meta = self.live_meta_for(task);
        let has_thread = meta.thread_index.is_some();

        div()
            .id("board-drawer-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(colors.scrim))
            .flex()
            .justify_end()
            .on_click(cx.listener(|s, _, _, cx| {
                s.board_ui.selected_task = None;
                cx.notify();
            }))
            .child(
                col()
                    .id("board-drawer-panel")
                    .w(px(400.))
                    .h_full()
                    .bg(rgb(colors.panel))
                    .border_l_1()
                    .border_color(rgb(colors.border))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // Drawer header
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .px_5()
                            .py_3()
                            .border_b_1()
                            .border_color(rgb(colors.row_border))
                            .child(
                                row()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_family(crate::theme::mono())
                                            .text_size(px(crate::theme::scaled_ui(12.)))
                                            .font_weight(FontWeight::MEDIUM)
                                            .text_color(rgb(colors.text))
                                            .child(task.key.clone()),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(12.)))
                                            .text_color(rgb(colors.quiet))
                                            .child(format!("· {}", self.board_ui.drawer_column.label())),
                                    ),
                            )
                            .child(
                                row()
                                    .gap_1()
                                    .child(
                                        row()
                                            .id("board-drawer-delete")
                                            .size(px(26.))
                                            .justify_center()
                                            .rounded(px(colors.corner(6.)))
                                            .cursor_pointer()
                                            .text_color(rgb(colors.muted))
                                            .hover(|s| {
                                                s.bg(rgb(colors.hover)).text_color(rgb(colors.red))
                                            })
                                            .on_click(cx.listener(move |s, _, _, cx| {
                                                s.delete_board_task(task_id, cx);
                                            }))
                                            .child(icon(IconName::Delete).size(px(13.))),
                                    )
                                    .child(
                                        row()
                                            .id("board-drawer-close")
                                            .size(px(26.))
                                            .justify_center()
                                            .rounded(px(colors.corner(6.)))
                                            .cursor_pointer()
                                            .text_color(rgb(colors.muted))
                                            .hover(|s| {
                                                s.bg(rgb(colors.hover)).text_color(rgb(colors.text))
                                            })
                                            .on_click(cx.listener(|s, _, _, cx| {
                                                s.board_ui.selected_task = None;
                                                cx.notify();
                                            }))
                                            .child(icon(IconName::Close).size(px(13.))),
                                    ),
                            ),
                    )
                    // Drawer body
                    .child(
                        col()
                            .id("board-drawer-body")
                            .flex_1()
                            .min_h_0()
                            .p_5()
                            .gap_4()
                            .overflow_y_scroll()
                            .child(
                                col()
                                    .gap(px(6.))
                                    .child(label(colors, "Title"))
                                    .child(Input::new(&self.board_ui.drawer_title).small()),
                            )
                            .child(
                                col()
                                    .gap(px(6.))
                                    .child(label(colors, "Stage"))
                                    .child(
                                        row()
                                            .p(px(2.))
                                            .gap(px(2.))
                                            .rounded(px(colors.corner(7.)))
                                            .bg(rgb(colors.background))
                                            .children(BoardColumn::ALL.into_iter().map(|c| {
                                                let active = self.board_ui.drawer_column == c;
                                                div()
                                                    .id(("drawer-col", c as usize))
                                                    .flex_1()
                                                    .text_center()
                                                    .px(px(6.))
                                                    .py(px(4.))
                                                    .rounded(px(colors.corner(5.)))
                                                    .when(active, |s| {
                                                        s.bg(rgb(colors.panel))
                                                            .text_color(rgb(colors.text))
                                                            .font_weight(FontWeight::MEDIUM)
                                                    })
                                                    .when(!active, |s| {
                                                        s.text_color(rgb(colors.muted))
                                                            .hover(|h| h.text_color(rgb(colors.text)))
                                                    })
                                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |s, _, _, cx| {
                                                        s.board_ui.drawer_column = c;
                                                        cx.notify();
                                                    }))
                                                    .child(c.label())
                                            })),
                                    ),
                            )
                            .child(
                                col()
                                    .gap(px(6.))
                                    .child(label(colors, "Mode"))
                                    .child(
                                        row()
                                            .p(px(2.))
                                            .gap(px(2.))
                                            .rounded(px(colors.corner(7.)))
                                            .bg(rgb(colors.background))
                                            .children(TaskRunMode::ALL.into_iter().map(|m| {
                                                let active = self.board_ui.drawer_mode == m;
                                                div()
                                                    .id(("drawer-mode", m as usize))
                                                    .flex_1()
                                                    .text_center()
                                                    .px(px(6.))
                                                    .py(px(4.))
                                                    .rounded(px(colors.corner(5.)))
                                                    .when(active, |s| {
                                                        s.bg(rgb(colors.panel))
                                                            .text_color(rgb(colors.text))
                                                            .font_weight(FontWeight::MEDIUM)
                                                    })
                                                    .when(!active, |s| {
                                                        s.text_color(rgb(colors.muted))
                                                            .hover(|h| h.text_color(rgb(colors.text)))
                                                    })
                                                    .text_size(px(crate::theme::scaled_ui(11.)))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |s, _, _, cx| {
                                                        s.board_ui.drawer_mode = m;
                                                        cx.notify();
                                                    }))
                                                    .child(m.label())
                                            })),
                                    ),
                            )
                            .child(
                                col()
                                    .gap(px(6.))
                                    .child(label(colors, "Prompt"))
                                    .child(
                                        div()
                                            .h(px(140.))
                                            .child(Input::new(&self.board_ui.drawer_prompt).h_full()),
                                    ),
                            )
                            // Live session telemetry summary when linked
                            .when(has_thread, |body| {
                                let tokens_label = meta
                                    .tokens_used
                                    .or(meta.total_tokens)
                                    .map(|n| format!("{} tok", super::dashboard::fmt_tokens(n)))
                                    .unwrap_or_else(|| "—".to_string());
                                let cache_label = meta
                                    .cache_pct
                                    .map(|p| format!("{p}%"))
                                    .unwrap_or_else(|| "—".to_string());
                                let cost_label = meta
                                    .cost
                                    .as_ref()
                                    .map(|(v, c)| Self::format_cost(*v, c))
                                    .unwrap_or_else(|| "—".to_string());
                                body.child(
                                    col()
                                        .p_3()
                                        .gap(px(6.))
                                        .rounded(px(colors.corner(8.)))
                                        .bg(rgb(colors.background))
                                        .child(
                                            row()
                                                .justify_between()
                                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                                .child(div().text_color(rgb(colors.muted)).child("Tokens"))
                                                .child(
                                                    div()
                                                        .font_family(crate::theme::mono())
                                                        .text_color(rgb(colors.text))
                                                        .child(tokens_label),
                                                ),
                                        )
                                        .child(
                                            row()
                                                .justify_between()
                                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                                .child(div().text_color(rgb(colors.muted)).child("Cache hit"))
                                                .child(
                                                    div()
                                                        .font_family(crate::theme::mono())
                                                        .text_color(rgb(colors.text))
                                                        .child(cache_label),
                                                ),
                                        )
                                        .child(
                                            row()
                                                .justify_between()
                                                .text_size(px(crate::theme::scaled_ui(11.5)))
                                                .child(div().text_color(rgb(colors.muted)).child("Cost"))
                                                .child(
                                                    div()
                                                        .font_family(crate::theme::mono())
                                                        .text_color(rgb(colors.text))
                                                        .child(cost_label),
                                                ),
                                        ),
                                )
                            }),
                    )
                    // Drawer footer: quiet secondary Save + single clear primary CTA
                    .child(
                        row()
                            .w_full()
                            .justify_between()
                            .px_5()
                            .py_3()
                            .border_t_1()
                            .border_color(rgb(colors.row_border))
                            .child(
                                div()
                                    .id("board-drawer-save")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(colors.corner(7.)))
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .text_color(rgb(colors.muted))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.save_board_drawer(cx);
                                    }))
                                    .child("Save"),
                            )
                            .child(if has_thread {
                                div()
                                    .id("board-drawer-open-chat")
                                    .px(px(13.))
                                    .py(px(6.))
                                    .rounded(px(colors.corner(7.)))
                                    .bg(rgb(colors.blue))
                                    .text_color(rgb(colors.primary_text))
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.open_board_task_in_chat(task_id, cx);
                                    }))
                                    .child("Open in Chat →")
                            } else {
                                div()
                                    .id("board-drawer-start")
                                    .px(px(13.))
                                    .py(px(6.))
                                    .rounded(px(colors.corner(7.)))
                                    .bg(rgb(colors.blue))
                                    .text_color(rgb(colors.primary_text))
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.save_board_drawer(cx);
                                        s.start_board_task(task_id, cx);
                                    }))
                                    .child("Start Agent")
                            }),
                    ),
            )
            .into_any_element()
    }

    fn render_new_task_modal(
        &self,
        project_name: &str,
        colors: Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        div()
            .id("board-new-modal-backdrop")
            .absolute()
            .inset_0()
            .bg(rgba(colors.scrim))
            .flex()
            .items_center()
            .justify_center()
            .p_5()
            .on_click(cx.listener(|s, _, _, cx| {
                s.board_ui.adding = false;
                cx.notify();
            }))
            .child(
                col()
                    .id("board-new-modal-panel")
                    .w(px(460.))
                    .p_5()
                    .gap_4()
                    .rounded(px(colors.corner(14.)))
                    .bg(rgb(colors.panel))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .shadow_lg()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(|_, _, cx| cx.stop_propagation())
                    // Header with title + subtle project context + dismiss button
                    .child(
                        row()
                            .justify_between()
                            .items_start()
                            .child(
                                col()
                                    .gap(px(2.))
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(14.5)))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(rgb(colors.text))
                                            .child("New Task"),
                                    )
                                    .child(
                                        div()
                                            .text_size(px(crate::theme::scaled_ui(11.5)))
                                            .text_color(rgb(colors.quiet))
                                            .child(format!("Saved to {project_name} board")),
                                    ),
                            )
                            .child(
                                row()
                                    .id("board-new-close")
                                    .size(px(24.))
                                    .justify_center()
                                    .rounded(px(colors.corner(6.)))
                                    .cursor_pointer()
                                    .text_color(rgb(colors.muted))
                                    .hover(|s| {
                                        s.bg(rgb(colors.hover)).text_color(rgb(colors.text))
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.board_ui.adding = false;
                                        cx.notify();
                                    }))
                                    .child(icon(IconName::Close).size(px(13.))),
                            ),
                    )
                    // Title input
                    .child(
                        col()
                            .gap(px(6.))
                            .child(label(colors, "Title"))
                            .child(Input::new(&self.board_ui.new_title).small()),
                    )
                    // Prompt input
                    .child(
                        col()
                            .gap(px(6.))
                            .child(label(colors, "Prompt"))
                            .child(
                                div()
                                    .h(px(108.))
                                    .child(Input::new(&self.board_ui.new_prompt).h_full()),
                            ),
                    )
                    // Clean recessed segmented controls (zero loud borders)
                    .child(
                        row()
                            .justify_between()
                            .gap_3()
                            .child(
                                col()
                                    .gap(px(6.))
                                    .child(label(colors, "When"))
                                    .child(
                                        row()
                                            .p(px(2.))
                                            .gap(px(2.))
                                            .rounded(px(colors.corner(7.)))
                                            .bg(rgb(colors.background))
                                            .children(
                                                [BoardColumn::Todo, BoardColumn::InProgress]
                                                    .into_iter()
                                                    .map(|c| {
                                                        let active =
                                                            self.board_ui.new_column == c;
                                                        div()
                                                            .id(("new-col", c as usize))
                                                            .px(px(9.))
                                                            .py(px(4.))
                                                            .rounded(px(colors.corner(5.)))
                                                            .when(active, |s| {
                                                                s.bg(rgb(colors.panel))
                                                                    .text_color(rgb(colors.text))
                                                                    .font_weight(FontWeight::MEDIUM)
                                                            })
                                                            .when(!active, |s| {
                                                                s.text_color(rgb(colors.muted))
                                                                    .hover(|h| {
                                                                        h.text_color(rgb(colors.text))
                                                                    })
                                                            })
                                                            .text_size(px(crate::theme::scaled_ui(
                                                                11.5,
                                                            )))
                                                            .cursor_pointer()
                                                            .on_click(cx.listener(
                                                                move |s, _, _, cx| {
                                                                    s.board_ui.new_column = c;
                                                                    cx.notify();
                                                                },
                                                            ))
                                                            .child(
                                                                if c == BoardColumn::InProgress {
                                                                    "Start now"
                                                                } else {
                                                                    "Plan"
                                                                },
                                                            )
                                                    }),
                                            ),
                                    ),
                            )
                            .child(
                                col()
                                    .gap(px(6.))
                                    .child(label(colors, "Mode"))
                                    .child(
                                        row()
                                            .p(px(2.))
                                            .gap(px(2.))
                                            .rounded(px(colors.corner(7.)))
                                            .bg(rgb(colors.background))
                                            .children(TaskRunMode::ALL.into_iter().map(|m| {
                                                let active = self.board_ui.new_mode == m;
                                                div()
                                                    .id(("new-mode", m as usize))
                                                    .px(px(8.))
                                                    .py(px(4.))
                                                    .rounded(px(colors.corner(5.)))
                                                    .when(active, |s| {
                                                        s.bg(rgb(colors.panel))
                                                            .text_color(rgb(colors.text))
                                                            .font_weight(FontWeight::MEDIUM)
                                                    })
                                                    .when(!active, |s| {
                                                        s.text_color(rgb(colors.muted))
                                                            .hover(|h| {
                                                                h.text_color(rgb(colors.text))
                                                            })
                                                    })
                                                    .text_size(px(crate::theme::scaled_ui(11.5)))
                                                    .cursor_pointer()
                                                    .on_click(cx.listener(move |s, _, _, cx| {
                                                        s.board_ui.new_mode = m;
                                                        cx.notify();
                                                    }))
                                                    .child(m.label())
                                            })),
                                    ),
                            ),
                    )
                    // Footer: quiet ghost Cancel + single primary CTA
                    .child(
                        row()
                            .justify_end()
                            .gap_2()
                            .pt(px(4.))
                            .child(
                                div()
                                    .id("board-new-cancel")
                                    .px(px(12.))
                                    .py(px(6.))
                                    .rounded(px(colors.corner(7.)))
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .text_color(rgb(colors.muted))
                                    .cursor_pointer()
                                    .hover(|s| {
                                        s.bg(rgb(colors.hover)).text_color(rgb(colors.text))
                                    })
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.board_ui.adding = false;
                                        cx.notify();
                                    }))
                                    .child("Cancel"),
                            )
                            .child(
                                div()
                                    .id("board-new-submit")
                                    .px(px(14.))
                                    .py(px(6.))
                                    .rounded(px(colors.corner(7.)))
                                    .bg(rgb(colors.blue))
                                    .text_color(rgb(colors.primary_text))
                                    .text_size(px(crate::theme::scaled_ui(12.)))
                                    .font_weight(FontWeight::MEDIUM)
                                    .cursor_pointer()
                                    .hover(|s| s.opacity(0.9))
                                    .on_click(cx.listener(|s, _, _, cx| {
                                        s.submit_board_new_task(cx);
                                    }))
                                    .child(if self.board_ui.new_column == BoardColumn::InProgress {
                                        "Add & Start"
                                    } else {
                                        "Add Task"
                                    }),
                            ),
                    ),
            )
            .into_any_element()
    }
}
