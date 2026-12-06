//! The ⌘ K panel: one box to jump to a tab, a thread or a project, or to run
//! any of the app's commands. With nothing typed it offers the open tabs, the
//! threads touched last and every command; typing ranks them all together.
use super::{ui::*, *};
use crate::{icons::Glyph, pstack::PStackPhase};
use gpui_component::{
    Icon, IconName,
    input::{Input, InputState},
    kbd::Kbd,
    scroll::ScrollableElement,
};

/// Rows the panel lists at most once something is typed.
const SHOWN: usize = 40;
/// Threads offered with nothing typed.
const RECENT_THREADS: usize = 6;

pub(super) struct Launcher {
    pub input: Entity<InputState>,
    restore_focus: Option<FocusHandle>,
    pub open: bool,
    pub selected: usize,
    pub scroll: ScrollHandle,
}

impl Launcher {
    pub fn new(window: &mut Window, cx: &mut Context<Workspace>) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search tabs, threads and commands…")
        });
        cx.subscribe(&input, |s, _, e: &gpui_component::input::InputEvent, cx| {
            if let gpui_component::input::InputEvent::Change = e {
                s.launcher.selected = 0;
                s.launcher.scroll.scroll_to_item(0);
                cx.notify();
            }
        })
        .detach();
        Self {
            input,
            restore_focus: None,
            open: false,
            selected: 0,
            scroll: ScrollHandle::new(),
        }
    }
}

enum Target {
    Command(Box<dyn Action>),
    /// Run a built-in P-Stack workflow phase prompt in the active thread.
    PStack(PStackPhase),
    /// Start a fresh thread seeded with a compact digest of the current thread.
    CompactAndContinue,
    /// Start a fresh thread to generate initial `.codebase-indexer/docs/` files.
    IndexCodebase,
    /// Start a fresh thread to incrementally update `.codebase-indexer/docs/`.
    UpdateCodebaseIndex,
    /// A tab of the current project, by its id.
    Tab(usize),
    /// A thread by its project's index and its own id.
    Thread(usize, usize),
    Project(usize),
}

struct Item {
    icon: Icon,
    name: String,
    detail: String,
    target: Target,
    /// The heading it's listed under while nothing is typed.
    section: &'static str,
}

fn action_commands() -> Vec<(&'static str, Icon, Box<dyn Action>)> {
    vec![
        ("New Thread", Glyph::Compose.into(), Box::new(NewThread)),
        (
            "Open Terminal",
            Glyph::Terminal.into(),
            Box::new(OpenTerminal),
        ),
        ("Go to File", IconName::Search.into(), Box::new(FindInFiles)),
        (
            "Find in Thread",
            IconName::Search.into(),
            Box::new(FindInThread),
        ),
        (
            "Add Project",
            Glyph::FolderPlus.into(),
            Box::new(AddProject),
        ),
        ("Show Context", Glyph::Gauge.into(), Box::new(ShowContext)),
        (
            "Show Changes",
            Glyph::FileDiff.into(),
            Box::new(ShowChanges),
        ),
        ("Show Files", Glyph::Files.into(), Box::new(ShowFiles)),
        (
            "Toggle Threads Sidebar",
            IconName::PanelLeft.into(),
            Box::new(ToggleThreads),
        ),
        (
            "Toggle Side Panel",
            IconName::PanelRight.into(),
            Box::new(ToggleSide),
        ),
        ("Next Tab", IconName::ChevronRight.into(), Box::new(NextTab)),
        (
            "Previous Tab",
            IconName::ChevronLeft.into(),
            Box::new(PreviousTab),
        ),
        ("Go Back", IconName::ArrowLeft.into(), Box::new(GoBack)),
        (
            "Go Forward",
            IconName::ArrowRight.into(),
            Box::new(GoForward),
        ),
        (
            "Preferences",
            IconName::Settings.into(),
            Box::new(OpenPreferences),
        ),
        (
            "Prototypes",
            Glyph::Sparkle.into(),
            Box::new(OpenPrototypes),
        ),
        (
            "Toggle Snow",
            Glyph::Sparkle.into(),
            Box::new(ToggleSnow),
        ),
    ]
}

fn pstack_icon(phase: PStackPhase) -> Icon {
    match phase {
        PStackPhase::Plan => Glyph::Brain.into(),
        PStackPhase::Patch => Glyph::Pencil.into(),
        PStackPhase::Prove => Glyph::ShieldCheck.into(),
        PStackPhase::Polish => Glyph::Sparkle.into(),
    }
}

/// The app's commands as the panel names them.
fn commands() -> Vec<Item> {
    let mut actions = action_commands().into_iter().map(|(name, icon, action)| Item {
        icon,
        name: name.into(),
        detail: String::new(),
        target: Target::Command(action),
        section: "Commands",
    });
    let mut items = Vec::new();
    if let Some(new_thread) = actions.next() {
        items.push(new_thread);
    }
    items.push(Item {
        icon: Glyph::Archive.into(),
        name: "Compact & Continue".into(),
        detail: "Start a fresh thread with a compact digest of the current thread".into(),
        target: Target::CompactAndContinue,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::FileCode.into(),
        name: "Index Codebase".into(),
        detail: "Generate lean codebase index docs for the current project".into(),
        target: Target::IndexCodebase,
        section: "Commands",
    });
    items.push(Item {
        icon: Glyph::RotateCcw.into(),
        name: "Update Codebase Index".into(),
        detail: "Incrementally update codebase index docs for recent changes".into(),
        target: Target::UpdateCodebaseIndex,
        section: "Commands",
    });
    for phase in PStackPhase::ALL {
        items.push(Item {
            icon: pstack_icon(phase),
            name: phase.title().into(),
            detail: phase.subtitle().into(),
            target: Target::PStack(phase),
            section: "Commands",
        });
    }
    items.extend(actions);
    items
}

/// How well `query` (lowercase, no spaces) fits `text`: its characters in
/// order, scoring runs, word starts and a match at the very start.
fn score(query: &[char], text: &str) -> Option<i32> {
    if query.is_empty() {
        return Some(0);
    }
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let mut score = 0;
    let mut last: Option<usize> = None;
    let mut from = 0;
    for q in query {
        let i = from + text[from..].iter().position(|c| c == q)?;
        if last.is_some_and(|l| i == l + 1) {
            score += 8;
        }
        if i == 0 || !text[i - 1].is_alphanumeric() {
            score += 10;
        }
        last = Some(i);
        from = i + 1;
    }
    if text
        .iter()
        .collect::<String>()
        .starts_with(&query.iter().collect::<String>())
    {
        score += 30;
    }
    Some(score - text.len() as i32 / 8)
}

impl Workspace {
    pub(super) fn open_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.launcher.open {
            return self.close_launcher(window, cx);
        }
        self.launcher.restore_focus = window.focused(cx);
        self.launcher.open = true;
        self.launcher.selected = 0;
        self.launcher.scroll.scroll_to_item(0);
        self.launcher.input.update(cx, |s, cx| {
            s.set_value("", window, cx);
            s.focus(window, cx);
        });
        cx.notify();
    }

    pub(super) fn close_launcher(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.launcher.open = false;
        if let Some(focus) = self.launcher.restore_focus.take() {
            focus.focus(window);
        } else {
            self.focus.focus(window);
        }
        cx.notify();
    }

    /// Everything the panel offers for what's typed, best first.
    fn launcher_items(&self, cx: &App) -> Vec<Item> {
        let query: Vec<char> = self
            .launcher
            .input
            .read(cx)
            .value()
            .to_lowercase()
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        let many_projects = self.projects.len() > 1;
        let mut items = Vec::new();
        for t in self
            .tabs
            .iter()
            .enumerate()
            .filter(|(i, t)| *i != self.active && t.kind != TabKind::Chat)
            .map(|(_, t)| t)
        {
            let (name, detail) = self.tab_name(&t.kind);
            items.push(Item {
                icon: chrome::tab_glyph(&t.kind),
                name,
                detail,
                target: Target::Tab(t.id),
                section: "Open tabs",
            });
        }
        let mut threads: Vec<(Option<i64>, usize, &Thread)> = self
            .projects
            .iter()
            .enumerate()
            .flat_map(|(p, project)| project.threads.iter().map(move |t| (t.last_active(), p, t)))
            .filter(|(_, p, t)| {
                self.project_visible(*p)
                    && !t.is_blank()
                    && !(*p == self.project
                        && self
                            .current_thread()
                            .is_some_and(|current| current.id == t.id))
            })
            .collect();
        threads.sort_by(|a, b| b.0.cmp(&a.0));
        if query.is_empty() {
            threads.truncate(RECENT_THREADS);
        }
        for (_, p, t) in threads {
            let detail = if many_projects {
                self.projects[p].name.clone()
            } else {
                String::new()
            };
            let icon = chrome::agent_glyph(self.settings.agents.get(t.agent));
            items.push(Item {
                icon,
                name: t.title.to_string(),
                detail,
                target: Target::Thread(p, t.id),
                section: "Recent threads",
            });
        }
        items.extend(commands());
        if !query.is_empty() {
            for (i, project) in self
                .projects
                .iter()
                .enumerate()
                .filter(|(i, _)| *i != self.project && self.project_visible(*i))
            {
                items.push(Item {
                    icon: IconName::Folder.into(),
                    name: project.name.clone(),
                    detail: "Project".into(),
                    target: Target::Project(i),
                    section: "Projects",
                });
            }
            let mut ranked: Vec<(i32, Item)> = items
                .into_iter()
                .filter_map(|item| score(&query, &item.name).map(|s| (s, item)))
                .collect();
            // Stable: on a tie, the order above (tabs, threads, commands) holds.
            ranked.sort_by(|a, b| b.0.cmp(&a.0));
            items = ranked
                .into_iter()
                .take(SHOWN)
                .map(|(_, item)| item)
                .collect();
        }
        items
    }

    pub(super) fn launcher_step(&mut self, step: isize, cx: &mut Context<Self>) {
        let n = self.launcher_items(cx).len();
        if n == 0 {
            return;
        }
        self.launcher.selected =
            (self.launcher.selected as isize + step).rem_euclid(n as isize) as usize;
        self.launcher.scroll.scroll_to_item(self.launcher.selected);
        cx.notify();
    }

    pub(super) fn launcher_pick(
        &mut self,
        index: Option<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut items = self.launcher_items(cx);
        let index = index.unwrap_or(self.launcher.selected);
        if index >= items.len() {
            return;
        }
        let item = items.swap_remove(index);
        self.close_launcher(window, cx);
        match item.target {
            Target::Command(action) => window.dispatch_action(action, cx),
            Target::PStack(phase) => self.start_pstack_phase(phase, window, cx),
            Target::CompactAndContinue => self.compact_and_continue(window, cx),
            Target::IndexCodebase => self.index_codebase(window, cx),
            Target::UpdateCodebaseIndex => self.update_codebase_index(window, cx),
            Target::Tab(id) => {
                if let Some(i) = self.tabs.iter().position(|t| t.id == id) {
                    self.active = i;
                    self.focus_terminal(cx);
                }
            }
            Target::Thread(project, id) => {
                self.select_project(project, cx);
                if let Some(i) = self
                    .current_project()
                    .threads
                    .iter()
                    .position(|t| t.id == id)
                {
                    self.select_thread(i, cx);
                }
            }
            Target::Project(project) => self.select_project(project, cx),
        }
        cx.notify();
    }

    pub(super) fn launcher_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let items = self.launcher_items(cx);
        let typed = !self.launcher.input.read(cx).value().trim().is_empty();
        let selected = self.launcher.selected.min(items.len().saturating_sub(1));
        let small = px(crate::theme::scaled_ui(11.));
        let mut list = col().py_1();
        let mut section = "";
        for (i, item) in items.iter().enumerate() {
            let heading = (!typed && item.section != section).then(|| {
                section = item.section;
                label(colors, item.section)
                    .px_3()
                    .pt(px(if i == 0 { 2. } else { 8. }))
                    .pb_1()
                    .text_size(small)
                    .text_color(rgb(colors.quiet))
            });
            let shortcut = match &item.target {
                Target::Command(action) => Kbd::binding_for_action(action.as_ref(), None, window),
                _ => None,
            };
            let detail = (!item.detail.is_empty()).then(|| {
                (
                    SharedString::from(item.detail.clone()),
                    Hsla::from(rgb(colors.quiet)),
                )
            });
            let row = row()
                .id(("launcher-item", i))
                .h(px(30.))
                .mx_1()
                .px_2()
                .gap(px(8.))
                .rounded(px(6.))
                .cursor_pointer()
                .when(i == selected, |s| s.bg(rgb(colors.selected)))
                .when(i != selected, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                .child(icon(item.icon.clone()).text_color(rgb(colors.muted)))
                .child(
                    line_with_detail(item.name.clone(), detail, 18.)
                        .flex_1()
                        .min_w_0(),
                )
                .when_some(shortcut, |s, kbd| s.child(kbd))
                .on_click(
                    cx.listener(move |s, _, window, cx| s.launcher_pick(Some(i), window, cx)),
                );
            list = list.child(col().children(heading).child(row));
        }
        if items.is_empty() {
            list = list.child(
                label(colors, "Nothing matches.")
                    .px_3()
                    .py_2()
                    .text_color(rgb(colors.muted)),
            );
        }
        div()
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .justify_center()
            .items_start()
            .pt(px(72.))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, window, cx| s.close_launcher(window, cx)),
            )
            .child(
                col()
                    .id("launcher")
                    .key_context("Launcher")
                    .w(px(560.))
                    .max_h(px(440.))
                    .bg(rgb(colors.popover))
                    .border_1()
                    .border_color(rgb(colors.popover_border))
                    .rounded(px(10.))
                    .shadow_lg()
                    .overflow_hidden()
                    .debug_selector(|| "launcher".into())
                    // Clicks inside stay inside.
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        row()
                            .flex_shrink_0()
                            .h(px(40.))
                            .px_3()
                            .border_b_1()
                            .border_color(rgb(colors.border))
                            .child(
                                Input::new(&self.launcher.input)
                                    .flex_1()
                                    .appearance(false)
                                    .prefix(icon(IconName::Search).text_color(rgb(colors.muted))),
                            ),
                    )
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .child(
                                div()
                                    .id("launcher-items")
                                    .size_full()
                                    .overflow_y_scroll()
                                    .track_scroll(&self.launcher.scroll)
                                    .child(list),
                            )
                            .vertical_scrollbar(&self.launcher.scroll),
                    ),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::score;

    fn q(s: &str) -> Vec<char> {
        s.chars().collect()
    }

    #[test]
    fn matches_characters_in_order() {
        assert!(score(&q("ot"), "Open Terminal").is_some());
        assert!(score(&q("oterm"), "Open Terminal").is_some());
        assert!(score(&q("to"), "Open Terminal").is_none());
    }

    #[test]
    fn prefers_word_starts_and_prefixes() {
        let term = score(&q("term"), "Open Terminal").unwrap();
        let scattered = score(&q("term"), "Toggle Threads Sidebar").unwrap_or(i32::MIN);
        assert!(term > scattered);
        assert!(
            score(&q("new"), "New Thread").unwrap()
                > score(&q("new"), "Go to File: renew").unwrap_or(i32::MIN)
        );
    }

    #[test]
    fn includes_pstack_and_compact_commands() {
        let items = super::commands();
        for phase in crate::pstack::PStackPhase::ALL {
            let item = items
                .iter()
                .find(|item| matches!(item.target, super::Target::PStack(p) if p == phase))
                .unwrap_or_else(|| panic!("missing launcher item for {phase:?}"));
            assert_eq!(item.name, phase.title());
            assert_eq!(item.detail, phase.subtitle());
            assert_eq!(item.section, "Commands");
        }

        let compact = items
            .iter()
            .find(|item| matches!(item.target, super::Target::CompactAndContinue))
            .expect("missing Compact & Continue launcher item");
        assert_eq!(compact.name, "Compact & Continue");
        assert_eq!(
            compact.detail,
            "Start a fresh thread with a compact digest of the current thread"
        );
        assert_eq!(compact.section, "Commands");
    }

    #[test]
    fn ranks_pstack_and_compact_queries() {
        assert!(score(&q("pstack"), "P-Stack: Plan").is_some());
        assert!(score(&q("plan"), "P-Stack: Plan").is_some());
        assert!(score(&q("patch"), "P-Stack: Patch").is_some());
        assert!(score(&q("prove"), "P-Stack: Prove").is_some());
        assert!(score(&q("polish"), "P-Stack: Polish").is_some());
        assert!(score(&q("compact"), "Compact & Continue").is_some());
        assert!(score(&q("prototypes"), "P-Stack: Prove").is_none());
        assert!(score(&q("prototypes"), "Compact & Continue").is_none());
    }

    #[test]
    fn includes_and_ranks_codebase_index_commands() {
        let items = super::commands();
        let index = items
            .iter()
            .find(|item| matches!(item.target, super::Target::IndexCodebase))
            .expect("missing Index Codebase launcher item");
        assert_eq!(index.name, "Index Codebase");
        assert!(!index.detail.is_empty());
        assert_eq!(index.section, "Commands");

        let update = items
            .iter()
            .find(|item| matches!(item.target, super::Target::UpdateCodebaseIndex))
            .expect("missing Update Codebase Index launcher item");
        assert_eq!(update.name, "Update Codebase Index");
        assert!(!update.detail.is_empty());
        assert_eq!(update.section, "Commands");

        let index_q: Vec<char> = "index".chars().collect();
        let index_score = score(&index_q, &index.name).unwrap();
        let update_for_index_score = score(&index_q, &update.name).unwrap();
        assert!(index_score > update_for_index_score);

        let update_q: Vec<char> = "update index"
            .chars()
            .filter(|c| !c.is_whitespace())
            .collect();
        assert!(score(&update_q, &update.name).is_some());
        assert!(score(&update_q, &index.name).is_none());
    }
}
