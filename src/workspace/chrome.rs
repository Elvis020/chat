//! The frame around a thread: title bar, unified sidebar, thread list, tab strip
//! and status bar.
use super::ui::*;
use super::*;
use crate::icons::Glyph;
use gpui::{Animation, AnimationExt};
use std::time::Duration;
use gpui_component::{
    Icon, IconName, Sizable, TitleBar, input::Input, tooltip::Tooltip,
};

/// Threads with nothing new for this long fade back in the list: three days.
const STALE_THREAD_MS: i64 = 3 * 24 * 60 * 60 * 1000;

/// A compact relative age for the thread list, with stable boundaries so rows
/// don't shift between wordy date formats as they age.
pub(super) fn short_age(at_ms: i64, now_ms: i64) -> String {
    let age = now_ms.saturating_sub(at_ms).max(0);
    const MINUTE: i64 = 60_000;
    const HOUR: i64 = 60 * MINUTE;
    const DAY: i64 = 24 * HOUR;
    const WEEK: i64 = 7 * DAY;

    match age {
        0..MINUTE => "now".into(),
        MINUTE..HOUR => format!("{}m", age / MINUTE),
        HOUR..DAY => format!("{}h", age / HOUR),
        DAY..WEEK => format!("{}d", age / DAY),
        _ => format!("{}w", age / WEEK),
    }
}

/// The thread list's sections, by the day a thread's sort time falls on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Day {
    Today,
    Yesterday,
    Older,
}
impl Day {
    fn title(self) -> &'static str {
        match self {
            Day::Today => "Today",
            Day::Yesterday => "Yesterday",
            Day::Older => "Older",
        }
    }
}

/// The order the list shows `threads` in, newest first by `sort`, each with
/// its section. A thread with nothing in it yet is new: it leads. One with no
/// times to go on goes last, among the older ones. Ties keep the stored order.
pub(super) fn thread_order(threads: &[Thread], sort: ThreadSort, now: chrono::DateTime<chrono::Local>) -> Vec<(Day, usize)> {
    use chrono::TimeZone;
    let key = |t: &Thread| {
        if t.is_blank() {
            return Some(now.timestamp_millis());
        }
        match sort {
            ThreadSort::LastActive => t.last_active(),
            ThreadSort::Created => t.started(),
        }
    };
    let today = now.date_naive();
    let day = |at: Option<i64>| {
        let Some(date) = at.and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single()).map(|d| d.date_naive()) else {
            return Day::Older;
        };
        if date >= today {
            Day::Today
        } else if Some(date) == today.pred_opt() {
            Day::Yesterday
        } else {
            Day::Older
        }
    };
    let mut order: Vec<(Option<i64>, usize)> = threads.iter().enumerate().map(|(i, t)| (key(t), i)).collect();
    // `None` sorts below every time.
    order.sort_by(|a, b| b.0.cmp(&a.0));
    order.into_iter().map(|(at, i)| (day(at), i)).collect()
}

pub fn tab_glyph(kind: &TabKind) -> Icon {
    match kind {
        TabKind::Chat => Glyph::Message.into(),
        TabKind::File(_) => Glyph::FileCode.into(),
        TabKind::Diff(_) | TabKind::GitDiff(..) => Glyph::FileDiff.into(),
        TabKind::Terminal(_) => Glyph::Terminal.into(),
        TabKind::ServerLog(..) => Glyph::Zap.into(),
        TabKind::LoginTerminal { .. } => Glyph::Terminal.into(),
        TabKind::Prototype(_) => Glyph::Columns.into(),
    }
}

/// An agent's mark: Claude's or OpenAI's for theirs, a robot for anything else.
pub fn agent_glyph(spec: Option<&crate::settings::AgentSpec>) -> Icon {
    match spec.and_then(|s| s.brand()) {
        Some(glyph) => glyph.into(),
        None => IconName::Bot.into(),
    }
}

/// A thread's state as a small leading mark.
fn state_mark(colors: Palette, state: ThreadState, unread: bool) -> AnyElement {
    match state {
        ThreadState::Running => spinner(colors).into_any_element(),
        ThreadState::Waiting => icon(Glyph::CircleDot).size(px(13.)).text_color(rgb(colors.blue)).into_any_element(),
        ThreadState::Done => div()
            .size(px(13.))
            .flex()
            .items_center()
            .justify_center()
            .child(div().size(px(6.)).rounded_full().bg(rgb(if unread { colors.blue } else { colors.quiet })))
            .into_any_element(),
        ThreadState::Idle => icon(Glyph::CircleDashed).size(px(13.)).text_color(rgb(colors.quiet)).into_any_element(),
        ThreadState::Failed => icon(IconName::TriangleAlert)
            .size(px(13.))
            .text_color(rgb(if unread { colors.red } else { colors.quiet }))
            .into_any_element(),
    }
}

/// The widest a tab's label grows before it ends in an ellipsis.
const TAB_LABEL: f32 = 200.;

/// How long a project goes without activity before its colour greys out.
const STALE_MS: i64 = 24 * 60 * 60 * 1000;

/// `core` breathing while an agent works: a halo swells out of it, fading as
/// it goes, once every 2.4s. The halo is painted rather than laid out, so it
/// grows by fractions of a pixel instead of stepping a whole one at a time, and
/// it fades over the whole beat, so there's no still gap before the next one.
fn pulse(id: impl Into<ElementId>, color: u32, core: Div) -> Div {
    if crate::motion::reduced() {
        return div().relative().child(core);
    }

    const REACH: f32 = 4.;
    let halo = div().absolute().top(px(-REACH)).left(px(-REACH)).right(px(-REACH)).bottom(px(-REACH)).with_animation(
        id,
        Animation::new(Duration::from_millis(2400)).repeat(),
        move |halo, t| {
            let inset = REACH * (1. - t).powi(3);
            let alpha = 0.5 * (1. - t).powf(1.5);
            halo.child(
                canvas(
                    |_, _, _| {},
                    move |b, _, window, _| {
                        let ring = Bounds::new(
                            point(b.left() + px(inset), b.top() + px(inset)),
                            size(b.size.width - px(2. * inset), b.size.height - px(2. * inset)),
                        );
                        window.paint_quad(fill(ring, Hsla::from(rgb(color)).opacity(alpha)).corner_radii(ring.size.height / 2.));
                    },
                )
                .size_full(),
            )
        },
    );
    div().relative().child(halo).child(core)
}

fn dot(color: u32) -> Div {
    div().size(px(8.)).rounded_full().bg(rgb(color))
}

/// A project being dragged to a new position in the sidebar.
#[derive(Clone)]
struct DraggedProject {
    index: usize,
    name: String,
}
impl Render for DraggedProject {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = palette(cx);
        row()
            .opacity(0.9)
            .px_3()
            .py_1()
            .gap_2()
            .rounded(px(8.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .text_color(rgb(colors.text))
            .child(icon(IconName::Folder).size(px(14.)))
            .child(self.name.clone())
    }
}

impl Workspace {
    pub(super) fn agent_glyph(&self, agent: usize) -> Icon {
        agent_glyph(self.settings.agents.get(agent))
    }
    /// What a right-click on a project offers.
    fn project_menu(&mut self, index: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let Some(this) = weak.upgrade() else { return Vec::new() };
            let Some(project) = this.read(cx).projects.get(index) else { return Vec::new() };
            let mut entries = vec![crate::menu::Entry::Label(project.name.clone().into())];
            let rename = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Rename…").icon(Glyph::Pencil).on_click(move |window, cx| {
                    let _ = rename.update(cx, |s, cx| s.start_rename(index, position, window, cx));
                }),
            ));
            let add = weak.clone();
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Add folder…").icon(Glyph::FolderPlus).on_click(move |window, cx| {
                    let _ = add.update(cx, |s, cx| s.add_folders(index, window, cx));
                }),
            ));
            let remove = weak.clone();
            entries.push(crate::menu::Entry::Separator);
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Remove from sidebar")
                    .icon(IconName::Close)
                    .on_click(move |_, cx| {
                        let _ = remove.update(cx, |s, cx| s.remove_project(index, cx));
                    }),
            ));
            entries
        });
        self.open_popover(
            true,
            "project-menu",
            position,
            Corner::TopLeft,
            200.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Resolve a project insertion gap from the pointer at drop time. GPUI can
    /// start a drag on the same move that reaches its destination, before any
    /// row receives `on_drag_move`, so the former hover slot is only a hint.
    fn project_drop_slot(&self, position: Point<Pixels>) -> Option<usize> {
        let y = position.y - self.project_scroll.offset().y;
        let visible: Vec<_> = self.visible_project_indices().collect();
        let chats = self.project_scroll.bounds_for_item(0)?;

        // Chats is always first and never a drop target.
        if y <= chats.bottom() {
            return None;
        }

        for (visible_index, index) in visible.iter().copied().enumerate().skip(1) {
            let bounds = self.project_scroll.bounds_for_item(visible_index)?;
            if y <= bounds.center().y {
                return Some(index);
            }
        }

        visible.last().copied().map(|index| index + 1)
    }

    /// A right-click on a file or folder in the Files page.
    pub(super) fn file_menu(&mut self, path: PathBuf, dir: bool, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let editors = self.editors.clone();
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let mut entries = vec![open_with_item(&editors, &path, dir)];
            entries.push(reveal_item(&editors, &path));
            if !dir {
                entries.extend(link_entries(&weak, &path, None, position));
            }
            entries
        });
        self.open_popover(
            true,
            "file-menu",
            position,
            Corner::TopLeft,
            200.,
            None,
            build,
            window,
            cx,
        );
    }

    /// The right-click menu on a diff — a row that opens one, or its tab.
    pub(super) fn diff_menu(&mut self, path: PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let editors = self.editors.clone();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let open = weak.clone();
            let target = path.clone();
            let mut entries = vec![crate::menu::Entry::Item(
                crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                    let _ = open.update(cx, |s, cx| s.open(TabKind::File(target.clone()), cx));
                }),
            )];
            if path.is_file() {
                entries.push(open_with_item(&editors, &path, false));
                entries.extend(link_entries(&weak, &path, None, position));
            }
            entries
        });
        self.open_popover(
            true,
            "diff-menu",
            position,
            Corner::TopLeft,
            180.,
            None,
            build,
            window,
            cx,
        );
    }

    /// A tab's right-click menu. The tab is found by id when an item is picked,
    /// as its place in the strip may have changed since the menu opened.
    fn tab_menu(&mut self, id: usize, position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter().find(|t| t.id == id) else { return };
        let (kind, pinned) = (tab.kind.clone(), tab.pinned);
        let others = self.tabs.iter().any(|t| t.id != id && !t.fixed());
        let weak = cx.weak_entity();
        let editors = self.editors.clone();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let act = |f: fn(&mut Workspace, usize, &mut Context<Workspace>)| {
                let weak = weak.clone();
                move |_: &mut Window, cx: &mut App| {
                    let _ = weak.update(cx, |s, cx| {
                        if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                            f(s, i, cx);
                        }
                    });
                }
            };
            let mut entries = Vec::new();
            if let TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind {
                let open = weak.clone();
                let target = path.clone();
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new("View file").icon(Glyph::FileCode).disabled(!path.is_file()).on_click(move |_, cx| {
                        let _ = open.update(cx, |s, cx| s.open(TabKind::File(target.clone()), cx));
                    }),
                ));
            }
            if let TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) = &kind
                && path.is_file()
            {
                entries.push(open_with_item(&editors, path, false));
                entries.extend(link_entries(&weak, path, None, position));
            }
            if matches!(kind, TabKind::Terminal(_)) {
                entries.push(crate::menu::Entry::Item(
                    crate::menu::Item::new(if pinned { "Unpin" } else { "Pin" }).icon(Glyph::Pin).on_click(act(Workspace::toggle_pin)),
                ));
            }
            if !entries.is_empty() {
                entries.push(crate::menu::Entry::Separator);
            }
            entries.push(crate::menu::Entry::Item(
                crate::menu::Item::new("Close others").icon(IconName::Close).disabled(!others).on_click(act(Workspace::close_others)),
            ));
            entries
        });
        self.open_popover(
            true,
            "tab-menu",
            position,
            Corner::TopLeft,
            180.,
            None,
            build,
            window,
            cx,
        );
    }

    /// A right-click on a file's code: links to the lines picked, or the one under the pointer.
    pub(super) fn code_menu(&mut self, path: PathBuf, lines: (usize, usize), position: Point<Pixels>, window: &mut Window, cx: &mut Context<Self>) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |_: &App| {
            let mut entries = link_entries(&weak, &path, Some(lines), position);
            if entries.is_empty() {
                entries.push(crate::menu::Entry::Item(crate::menu::Item::new("Not in a Git repository").disabled(true)));
            }
            entries
        });
        self.open_popover(
            true,
            "code-menu",
            position,
            Corner::TopLeft,
            200.,
            None,
            build,
            window,
            cx,
        );
    }

    /// Copy a link to `path` on its remote, saying how it went by the pointer.
    fn copy_link(&mut self, path: &Path, lines: Option<(usize, usize)>, permalink: bool, point: Point<Pixels>, cx: &mut Context<Self>) {
        match crate::git::remote_link(path, lines, permalink) {
            Ok(url) => {
                cx.write_to_clipboard(ClipboardItem::new_string(url));
                self.notice(if permalink { "Permalink copied" } else { "Link copied" }, point, cx);
            }
            Err(why) => self.notice(why, point, cx),
        }
    }

    pub(super) fn title(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let project = self.current_project();
        let dashboard = self.dashboard_open();
        TitleBar::new()
            .bg(rgb(colors.chrome))
            .border_b_0()
            .child(
                row()
                    .w_full()
                    .min_w_0()
                    .pr_2()
                    .gap_1()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .child(
                        // "Chat" opens the dashboard, and closes it again.
                        row()
                            .id("open-dashboard")
                            .debug_selector(|| "open-dashboard".into())
                            .gap(px(6.))
                            .px(px(5.))
                            .ml(px(-5.))
                            .py(px(1.))
                            .rounded(px(5.))
                            .when(dashboard, |s| s.bg(rgb(colors.hover)))
                            .hover(|s| s.bg(rgb(colors.hover)))
                            .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                                s.toggle_dashboard(!e.is_keyboard(), cx)
                            }))
                            .tooltip(move |w, cx| gpui_component::tooltip::Tooltip::new(if dashboard { "Back to threads" } else { "Usage dashboard" }).build(w, cx))
                            .child(icon(Glyph::Sparkle).text_color(rgb(colors.blue)))
                            .child(div().font_weight(FontWeight::MEDIUM).child("Chat")),
                    )
                    .child(div().text_color(rgb(colors.quiet)).child("/"))
                    .when(dashboard, |s| s.child(div().text_color(rgb(colors.muted)).child("Overview")))
                    .when(!dashboard, |s| s.child(div().text_color(rgb(colors.muted)).child(project.name.clone())))
                    .when_some(self.current_thread().filter(|_| !dashboard), |s, t| {
                        s.child(div().text_color(rgb(colors.quiet)).child("/"))
                            .child(div().min_w_0().truncate().child(t.title.clone()))
                    })
                    .child(div().flex_1())
                    .child(
                        self.anchor(
                            TERMINAL_BUTTON,
                            icon_button(colors, TERMINAL_BUTTON, Glyph::Terminal, "Terminal · ⌃ `")
                                .debug_selector(|| "terminal-button".into())
                                .on_click(cx.listener(|s, e: &ClickEvent, window, cx| {
                                    // Mouse-down outside already closed the folder picker: the click only closes it.
                                    if s.dismissed.take().is_some_and(|(a, at)| {
                                        a == TERMINAL_BUTTON
                                            && at.elapsed() < Duration::from_millis(400)
                                    }) {
                                        return;
                                    }
                                    s.open_terminal(!e.is_keyboard(), window, cx)
                                })),
                        ),
                    )
                    .child(
                        div().debug_selector(|| "title-open-files".into()).child(
                            icon_button(colors, "new-tab", IconName::Plus, "Open a file")
                                .debug_selector(|| "new-tab".into())
                                .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                                    s.side = Side::Files;
                                    s.set_side_open_from_click(true, !e.is_keyboard(), cx);
                                })),
                        ),
                    )
                    .child(
                        toggle(
                            colors,
                            "toggle-side",
                            IconName::PanelRight,
                            "Toggle side panel · ⌘ ⌥ B",
                            self.side_open,
                        )
                        .debug_selector(|| "toggle-side".into())
                        .on_click(cx.listener(
                            |s, e: &ClickEvent, _, cx| {
                                s.set_side_open_from_click(!s.side_open, !e.is_keyboard(), cx);
                            },
                        )),
                    ),
            )
            .into_any_element()
    }

    /// The thread at the top of the list as it's sorted.
    pub(super) fn first_listed(&self) -> usize {
        thread_order(&self.current_project().threads, self.settings.thread_sort, chrono::Local::now()).first().map_or(0, |(_, i)| *i)
    }

    /// The button that picks what orders the thread list.
    fn thread_sort_menu(&self, colors: Palette, cx: &mut Context<Self>) -> Div {
        let tip = match self.settings.thread_sort {
            ThreadSort::LastActive => "Sorted by last active",
            ThreadSort::Created => "Sorted by created",
        };
        let trigger = row()
            .id("thread-sort-button")
            .size(px(24.))
            .justify_center()
            .rounded(px(5.))
            .cursor_pointer()
            .text_color(rgb(colors.muted))
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .child(icon(IconName::SortDescending))
            .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx));
        self.popover_trigger("thread-sort", trigger, Corner::TopLeft, 180., None, |s, weak, _| {
            let item = |label: &'static str, sort: ThreadSort| {
                let weak = weak.clone();
                crate::menu::Entry::Item(crate::menu::Item::new(label).checked(s.settings.thread_sort == sort).on_click(move |_, cx| {
                    let _ = weak.update(cx, |s, cx| {
                        s.settings.thread_sort = sort;
                        let _ = s.settings.save();
                        cx.notify();
                    });
                }))
            };
            vec![
                crate::menu::Entry::Label("Sort threads by".into()),
                item("Last active", ThreadSort::LastActive),
                item("Created", ThreadSort::Created),
            ]
        }, cx)
    }

    pub(super) fn threads_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let project = self.current_project();
        let query = self.thread_search.read(cx).value().trim().to_string();
        let q = query.to_lowercase();
        // Content hits for this query, once the background search is back.
        let hits = self.thread_hits.as_ref().filter(|r| r.project == self.project && r.query == query);
        let searching = !q.is_empty() && hits.is_none();
        let now_ms = crate::model::now_ms();
        let mut list = col().py_1();
        let mut shown = 0;
        let mut section = None;
        for (day, i) in thread_order(&project.threads, self.settings.thread_sort, chrono::Local::now()) {
            let t = &project.threads[i];
            let hit = hits.and_then(|h| h.get(t.id));
            if !q.is_empty() && hit.is_none() && search::find(&t.title, &q).is_empty() {
                continue;
            }
            shown += 1;
            if section != Some(day) {
                section = Some(day);
                list = list.child(
                    div()
                        .px_3()
                        .pt(px(if shown == 1 { 6. } else { 14. }))
                        .pb(px(4.))
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(colors.quiet))
                        .child(day.title()),
                );
            }
            let active = self.thread == i;
            // Threads left alone for a while fade back, unless showing or asking
            // for attention. One with no times to go on stays as it is.
            let stale = !active
                && !t.unread
                && !t.state.busy()
                && t.last_active().is_some_and(|at| crate::model::now_ms() - at > STALE_THREAD_MS);
            // The row is just state and title; the rest waits in the tooltip.
            let tip = format!(
                "{} · {}",
                self.agent_name(t),
                match t.state {
                    ThreadState::Running => "Working",
                    ThreadState::Waiting => "Waiting for your answer",
                    ThreadState::Done => "Finished",
                    ThreadState::Failed => "Failed",
                    ThreadState::Idle => "Idle",
                }
            );
            list = list.child(
                row()
                    .id(("thread", i))
                    .h(px(32.))
                    .mx_2()
                    .px(px(10.))
                    .gap_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(active, |s| s.bg(rgb(colors.selected)))
                    .when(!active, |s| s.hover(|s| s.bg(rgb(colors.hover))))
                    .when(stale, |s| s.opacity(0.5))
                    .child(row().w(px(14.)).flex_shrink_0().justify_center().child(state_mark(colors, t.state, t.unread)))
                    .child(one_line(t.title.clone(), 18.).flex_1().min_w_0())
                    .when_some(t.last_active(), |s, at| {
                        s.child(
                            div()
                                .flex_shrink_0()
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .text_color(rgb(colors.quiet))
                                .child(short_age(at, now_ms)),
                        )
                    })
                    .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                    .on_click(cx.listener(move |s, _, _, cx| s.select_thread(i, cx))),
            );
            let Some(hit) = hit else { continue };
            // The paragraphs that matched, under the thread they're from.
            let mut group = col().mx_1().mb_1().pl(px(30.)).pr_2().gap(px(2.));
            for (n, snippet) in hit.snippets.iter().enumerate() {
                let marks = snippet
                    .marks
                    .iter()
                    .map(|m| (m.clone(), HighlightStyle { color: Some(rgb(colors.text).into()), font_weight: Some(FontWeight::SEMIBOLD), ..Default::default() }))
                    .collect::<Vec<_>>();
                group = group.child(
                    div()
                        .id(SharedString::from(format!("hit-{}-{n}", t.id)))
                        .px_1()
                        .py(px(2.))
                        .rounded(px(4.))
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(rgb(colors.muted))
                        .line_clamp(3)
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child(StyledText::new(snippet.text.clone()).with_highlights(marks))
                        .on_click(cx.listener({
                            let (block, nth) = (snippet.block, snippet.nth);
                            move |s, _, _, cx| s.reveal_hit(i, block, nth, cx)
                        })),
                );
            }
            if hit.more > 0 {
                group = group.child(
                    div()
                        .px_1()
                        .text_size(px(11.))
                        .text_color(rgb(colors.quiet))
                        .child(format!("{} more match{}", hit.more, if hit.more == 1 { "" } else { "es" })),
                );
            }
            list = list.child(group);
        }
        if searching {
            list = list.child(
                row().h(px(30.)).mx_1().px_2().gap_2().text_color(rgb(colors.muted)).child(row().w(px(14.)).justify_center().child(spinner(colors))).child("Searching…"),
            );
        } else if shown == 0 {
            list = list.child(div().p_3().text_color(rgb(colors.muted)).child(if q.is_empty() { "No threads yet" } else { "No matches" }));
        }

        let mut projects = col()
            .id("sidebar-project-scroll")
            .debug_selector(|| "sidebar-project-list".into())
            .max_h(px(184.))
            .flex_shrink_0()
            .overflow_y_scroll()
            .track_scroll(&self.project_scroll);

        let visible_projects: Vec<_> = self.visible_project_indices().collect();
        let visible_project_count = visible_projects.len();
        for (visible_index, i) in visible_projects.into_iter().enumerate() {
            let project = &self.projects[i];
            let active = self.project == i;
            let stale = project
                .threads
                .iter()
                .filter_map(|thread| thread.last_active())
                .max()
                .is_some_and(|at| crate::model::now_ms() - at > STALE_MS);
            let running = project
                .threads
                .iter()
                .any(|thread| thread.state == ThreadState::Running);
            let review = project
                .threads
                .iter()
                .any(|thread| thread.state == ThreadState::Waiting);
            let unread = project
                .threads
                .iter()
                .filter(|thread| thread.unread)
                .count();
            let tip = match project.path.as_deref() {
                Some(path) if project.folders.is_empty() => {
                    format!("{} · {}", project.name, tilde(path))
                }
                Some(path) => format!(
                    "{} · {} and {} more",
                    project.name,
                    tilde(path),
                    project.folders.len()
                ),
                None => "Chats · not tied to a project".to_string(),
            };
            let tip = if unread == 0 {
                tip
            } else {
                format!("{tip} · {unread} unread")
            };
            let path_project = project.path.is_some();
            let project_icon: Icon = if path_project {
                IconName::Folder.into()
            } else {
                Glyph::Message.into()
            };
            let dash = self
                .drop_slot
                .filter(|_| cx.has_active_drag())
                .and_then(|(from, slot)| {
                    if !path_project || from == i || slot == from || slot == from + 1 {
                        None
                    } else if slot == i {
                        Some(false)
                    } else if slot == i + 1 && visible_index + 1 == visible_project_count {
                        Some(true)
                    } else {
                        None
                    }
                });
            let dragged = DraggedProject {
                index: i,
                name: project.name.clone(),
            };

            projects = projects.child(
                row()
                    .id(("project", i))
                    .debug_selector(move || format!("sidebar-project-{visible_index}"))
                    .relative()
                    .h(px(30.))
                    .flex_shrink_0()
                    .mx_2()
                    .px(px(10.))
                    .gap_2()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .when(active, |s| {
                        s.bg(rgb(colors.selected)).text_color(rgb(colors.text))
                    })
                    .when(!active, |s| {
                        s.text_color(rgb(if stale { colors.quiet } else { colors.muted }))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    })
                    .child(icon(project_icon).size(px(14.)).text_color(rgb(if active {
                        colors.blue
                    } else {
                        colors.quiet
                    })))
                    .child(one_line(project.name.clone(), 18.).flex_1().min_w_0())
                    .when(running, |s| {
                        s.child(pulse(
                            ("project-pulse", i),
                            colors.orange,
                            dot(colors.orange),
                        ))
                    })
                    .when(!running && review, |s| s.child(dot(colors.blue)))
                    .when(unread > 0, |s| s.child(count_badge(colors, unread)))
                    .when_some(dash, |s, below| {
                        s.child(
                            div()
                                .absolute()
                                .left_3()
                                .right_3()
                                .when(below, |s| s.bottom(px(-1.)))
                                .when(!below, |s| s.top(px(-1.)))
                                .h(px(2.))
                                .rounded_full()
                                .bg(rgb(colors.blue)),
                        )
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |s, _, _, cx| s.select_project(i, cx)))
                    .on_drag_move(cx.listener(
                        move |s, event: &DragMoveEvent<DraggedProject>, _, cx| {
                            if !event.bounds.contains(&event.event.position) {
                                return;
                            }
                            if !path_project {
                                if s.drop_slot.take().is_some() {
                                    cx.notify();
                                }
                                return;
                            }
                            let below = event.event.position.y > event.bounds.center().y;
                            let slot = Some((event.drag(cx).index, i + below as usize));
                            if s.drop_slot != slot {
                                s.drop_slot = slot;
                                cx.notify();
                            }
                        },
                    ))
                    .when(path_project, |s| {
                        s.on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|s, _, _, cx| {
                                // A canceled drag has no drop event. Clear its former slot before
                                // a later drag starts so it cannot reorder from stale state.
                                if s.drop_slot.take().is_some() {
                                    cx.notify();
                                }
                            }),
                        )
                        .on_mouse_down(
                            MouseButton::Right,
                            cx.listener(move |s, event: &MouseDownEvent, window, cx| {
                                s.project_menu(i, event.position, window, cx);
                            }),
                        )
                        .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                    }),
            );
        }

        col()
            .size_full()
            .id("unified-sidebar")
            .debug_selector(|| "unified-sidebar".into())
            .bg(rgb(colors.chrome))
            .child(
                row()
                    .id("sidebar-new-thread")
                    .debug_selector(|| "sidebar-new-thread".into())
                    .h(px(34.))
                    .mx_2()
                    .mt_1()
                    .mb_2()
                    .px_3()
                    .gap_2()
                    .rounded(px(8.))
                    .bg(rgb(colors.panel))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .text_color(rgb(colors.text))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .tooltip(|w, cx| Tooltip::new("New thread · ⌘ N").build(w, cx))
                    .child(
                        icon(IconName::Plus)
                            .size(px(14.))
                            .text_color(rgb(colors.muted)),
                    )
                    .child("New Thread")
                    .on_click(cx.listener(|s, _, w, cx| s.new_thread(&NewThread, w, cx))),
            )
            .child(
                row()
                    .h(px(BAR))
                    .flex_shrink_0()
                    .mx_2()
                    .mb_1()
                    .pl(px(8.))
                    .pr_1()
                    .gap(px(2.))
                    .rounded(px(8.))
                    .bg(rgb(colors.panel))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        Input::new(&self.thread_search)
                            .flex_1()
                            .small()
                            .appearance(false)
                            .prefix(icon(IconName::Search).text_color(rgb(colors.muted)))
                            .cleanable(true),
                    )
                    .child(self.thread_sort_menu(colors, cx)),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(div().id("thread-list").size_full().overflow_y_scroll().track_scroll(&self.thread_scroll).child(list))
                    .slim_vertical_scrollbar(&self.thread_scroll),
            )
            .child(
                row()
                    .h(px(28.))
                    .px_3()
                    .mt_1()
                    .gap_2()
                    .border_t_1()
                    .border_color(rgb(colors.row_border))
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(colors.quiet))
                            .child("Projects"),
                    )
                    .child(
                        compact_icon_button(
                            colors,
                            "add-project",
                            IconName::Plus,
                            "Add project · ⌘ O",
                        )
                        .debug_selector(|| "add-project".into())
                        .on_click(
                            cx.listener(|s, _, window, cx| s.add_project(&AddProject, window, cx)),
                        ),
                    ),
            )
            .child(
                projects.on_drop(cx.listener(|s, dragged: &DraggedProject, window, cx| {
                    // The move which starts a drag can be consumed by GPUI before a
                    // row sees `on_drag_move`, so resolve from its release point.
                    s.drop_slot = None;
                    let slot = s.project_drop_slot(window.mouse_position());
                    if let Some(slot) = slot
                        .filter(|slot| dragged.index > 0 && *slot > 0 && *slot <= s.projects.len())
                    {
                        s.move_project(
                            dragged.index,
                            if slot > dragged.index { slot - 1 } else { slot },
                            cx,
                        );
                    } else {
                        cx.notify();
                    }
                })),
            )
            .child(
                row()
                    .id("open-prefs")
                    .debug_selector(|| "open-prefs".into())
                    .h(px(36.))
                    .flex_shrink_0()
                    .mx_2()
                    .my_1()
                    .px(px(10.))
                    .gap_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(transparent_black())
                    .cursor_pointer()
                    .tab_index(0)
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .text_color(rgb(colors.muted))
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .focus(|s| {
                        s.border_color(rgb(colors.text))
                            .bg(rgb(colors.hover))
                            .text_color(rgb(colors.text))
                    })
                    .child(icon(IconName::Settings).size(px(CHROME_ICON)))
                    .child(div().flex_1().child("Settings"))
                    .child(
                        div()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(colors.quiet))
                            .child("⌘,"),
                    )
                    .on_click(cx.listener(|s, e: &ClickEvent, window, cx| {
                        s.open_prefs_from_click(!e.is_keyboard(), window, cx)
                    })),
            )
            .into_any_element()
    }

    pub(super) fn tab_name(&self, kind: &TabKind) -> (String, String) {
        match kind {
            TabKind::Prototype(dir) => (crate::model::folder_name(dir), "Prototype".to_string()),
            TabKind::Chat => ("Chat".to_string(), String::new()),
            TabKind::File(path) | TabKind::Diff(path) | TabKind::GitDiff(path, _) => {
                let relative = self.current_project().relative(path);
                // Outside the project (a library's source), from home.
                let relative = if relative.is_absolute() {
                    crate::model::tilde(&relative)
                } else {
                    relative.to_string_lossy().into_owned()
                };
                let (name, dir) = split_path(&relative);
                let detail = match kind {
                    TabKind::GitDiff(_, staged) => {
                        let section = if *staged { "Staged" } else { "Unstaged" };
                        if dir.is_empty() {
                            section.to_string()
                        } else {
                            format!("{section} · {dir}")
                        }
                    }
                    _ => dir.to_string(),
                };
                (name.to_string(), detail)
            }
            TabKind::Terminal(cwd) => {
                // With several folders, which one it's in tells the terminals apart.
                let many = self.current_project().roots().len() > 1;
                (
                    "Terminal".to_string(),
                    if many {
                        crate::model::folder_name(cwd)
                    } else {
                        String::new()
                    },
                )
            }
            TabKind::ServerLog(name, root) => {
                let folder = root
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                (format!("{name} logs"), folder)
            }
            TabKind::LoginTerminal { label, .. } => (format!("Sign in · {label}"), String::new()),
        }
    }

    pub(super) fn tabs_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let tab_count = self.tabs.len();
        // The chat stays put at the start; the other tabs scroll behind it.
        let mut fixed_tabs = Vec::new();
        // Fixed heights, not `h_full`: percentages through the scroll strip can
        // resolve against an indefinite height and collapse the tabs to their content.
        let mut tabs = row()
            .id("tabs-scroll")
            .h(px(BAR))
            .gap_1()
            .overflow_x_scroll()
            .track_scroll(&self.tabs_scroll);
        // Bring the active tab into view when it changes. Children of the strip
        // are the unpinned tabs, so count those that come before it.
        if let Some(active) = self.tabs.get(self.active) {
            if self.tab_in_view.replace(Some(active.id)) != Some(active.id) && !active.fixed() {
                let index = self.tabs[..self.active].iter().filter(|t| !t.fixed()).count();
                self.tabs_scroll.scroll_to_item(index);
            }
        }
        for (i, t) in self.tabs.iter().enumerate() {
            let active = self.active == i;
            let pinned = t.fixed();
            let stale = self.stale(&t.kind).is_some();
            let group = SharedString::from(format!("tab-{}", t.id));
            let (name, detail) = self.tab_name(&t.kind);
            // What the tab holds in full: the label is cut short, the tooltip isn't.
            let tip = {
                let full = |path: &Path| crate::model::tilde(path);
                let what = match &t.kind {
                    TabKind::Chat => self.current_thread().map_or_else(|| "Chat".to_string(), |thread| thread.title.to_string()),
                    TabKind::File(path) => full(path),
                    TabKind::Diff(path) => format!("This thread's changes · {}", full(path)),
                    TabKind::GitDiff(path, staged) => format!("{} changes · {}", if *staged { "Staged" } else { "Unstaged" }, full(path)),
                    TabKind::Terminal(cwd) => format!("Terminal · {}", full(cwd)),
                    TabKind::ServerLog(name, root) => format!("{name} logs · {}", full(root)),
                    TabKind::LoginTerminal { cwd, label, .. } => {
                        format!("Sign in · {label}\n{}", full(cwd))
                    }
                    TabKind::Prototype(dir) => format!("Prototype · {}", full(dir)),
                };
                SharedString::from(if stale { format!("{what}\nOut of date — open it to see why") } else { what })
            };
            let tab = row()
                .id(("tab", t.id))
                .group(group.clone())
                .h(px(26.))
                .my(px(4.))
                .pl_3()
                .pr_1()
                .gap(px(6.))
                .flex_shrink_0()
                .rounded(px(7.))
                .cursor_pointer()
                .map(|s| {
                    if active {
                        s.bg(rgb(colors.selected)).text_color(rgb(colors.text))
                    } else {
                        s.text_color(rgb(colors.muted))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    }
                })
                .child(
                    icon(match (&t.kind, self.current_thread()) {
                        // The chat wears its agent's mark.
                        (TabKind::Chat, Some(thread)) => self.agent_glyph(thread.agent),
                        (kind, _) => tab_glyph(kind),
                    }).size(px(13.)).text_color(rgb(match (&t.kind, active) {
                        (TabKind::Diff(_) | TabKind::GitDiff(..), _) => colors.amber,
                        (_, true) => colors.blue,
                        _ => colors.muted,
                    })))
                    .child({
                        // Sized to the label, up to a cap past which it ends in an ellipsis.
                        let shown = if detail.is_empty() { name.clone() } else { format!("{name}  {detail}") };
                        let width = (text_width(window, &shown, 13.) + px(2.)).min(px(TAB_LABEL));
                        let detail = (!detail.is_empty()).then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet))));
                        // A stale tab's name is struck through (its text style reaches the label's runs).
                        line_with_detail(name, detail, 18.).w(width).flex_shrink_0().when(stale, |s| s.line_through())
                    })
                    .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                    .child(if pinned {
                        // The chat (or a pinned tab) can't be closed: a pin sits where the close button would.
                        row()
                            .size(px(22.))
                            .justify_center()
                            .child(icon(Glyph::Pin).size(px(11.)).text_color(rgb(colors.quiet)))
                    } else {
                        row().when(!active, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.))).child(
                            compact_icon_button(
                                colors,
                                ("close", t.id),
                                IconName::Close,
                                "Close tab · ⌘ W",
                            )
                            .debug_selector(move || format!("tab-close-{}", t.id))
                            .on_click(cx.listener(
                                move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.close(i, cx);
                                },
                            )),
                        )
                    })
                    .on_mouse_down(MouseButton::Middle, cx.listener(move |s, _, _, cx| s.close(i, cx)))
                    .on_mouse_down(MouseButton::Right, cx.listener({
                        let id = t.id;
                        move |s, e: &MouseDownEvent, window, cx| s.tab_menu(id, e.position, window, cx)
                    }))
                    .on_click(cx.listener(move |s, _, _, cx| {
                        s.active = i;
                        s.focus_terminal(cx);
                        cx.notify();
                    }));
            if pinned {
                fixed_tabs.push(tab.flex_shrink_0());
            } else {
                tabs = tabs.child(tab);
            }
        }
        row()
            .h(px(BAR))
            .flex_shrink_0()
            .debug_selector(move || format!("tabs-strip-{tab_count}"))
            .px_2()
            .gap_1()
            .bg(rgb(colors.background))
            .border_b_1()
            .border_color(rgb(colors.row_border))
            .children(fixed_tabs)
            .child(div().min_w_0().h(px(BAR)).child(tabs))
            .child(div().flex_1().h_full())
            .into_any_element()
    }

    /// Why a tab no longer shows anything current — its file is gone, or the
    /// change it shows has been undone or committed — if it doesn't.
    pub(super) fn stale(&self, kind: &TabKind) -> Option<&'static str> {
        match kind {
            TabKind::File(path) => (!path.exists()).then_some("This file has been deleted. Showing it as it was when opened."),
            TabKind::Diff(path) => {
                let changed = self.current_thread().is_some_and(|t| t.changes().iter().any(|c| &c.path == path));
                (!changed).then_some("This thread hasn't changed this file.")
            }
            TabKind::GitDiff(path, staged) => {
                // Only once the file's repository has been read; until then it's unknown.
                let snapshot = self.git_snapshots.values().filter_map(|s| s.as_ref().ok()).find(|s| path.starts_with(&s.root))?;
                let current = snapshot
                    .entries
                    .iter()
                    .any(|e| snapshot.root.join(&e.path) == *path && if *staged { e.staged() } else { e.unstaged() });
                (!current).then_some(if *staged {
                    "Nothing is staged in this file anymore. This diff is out of date."
                } else {
                    "Nothing is unstaged in this file anymore. This diff is out of date."
                })
            }
            TabKind::Chat
            | TabKind::Terminal(_)
            | TabKind::ServerLog(..)
            | TabKind::Prototype(_)
            | TabKind::LoginTerminal { .. } => None,
        }
    }

    pub(super) fn content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let tab = &self.tabs[self.active];
        let kind = &tab.kind;
        let body = match kind {
            TabKind::Chat => self.chat_view(window, cx),
            TabKind::File(path) => self.file_view(path.clone(), window, cx),
            // With no change to show, the page itself already says why.
            TabKind::Diff(path) => return self.diff_view(path.clone(), window, cx),
            TabKind::GitDiff(path, staged) => self.git_diff_view(path, *staged, window, cx),
            TabKind::Terminal(cwd) => return self.terminal_view(cwd, cx),
            TabKind::ServerLog(name, root) => return self.server_log_view(name, root, cx),
            TabKind::LoginTerminal { id, .. } => return self.login_terminal_view(*id, cx),
            TabKind::Prototype(dir) => {
                let dir = dir.clone();
                return self.prototype_view(tab.id, &dir, window, cx);
            }
        };
        // A Git diff that failed to load already says why in its place.
        let explained = match kind {
            TabKind::GitDiff(path, staged) => matches!(self.git_diffs.get(&(path.clone(), *staged)), Some(Err(_))),
            _ => false,
        };
        let Some(reason) = self.stale(kind).filter(|_| !explained) else { return body };
        let colors = palette(cx);
        col()
            .size_full()
            .child(
                row()
                    .flex_shrink_0()
                    .px_3()
                    .py(px(6.))
                    .gap(px(6.))
                    .bg(rgb(colors.amber_tint))
                    .border_b_1()
                    .border_color(rgb(colors.row_border))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .child(icon(IconName::TriangleAlert).size(px(13.)).text_color(rgb(colors.amber)))
                    .child(div().text_color(rgb(colors.text)).child(reason)),
            )
            .child(div().flex_1().min_h_0().child(body))
            .into_any_element()
    }

    pub(super) fn status(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let working = self.projects.iter().flat_map(|p| &p.threads).filter(|t| t.state.busy()).count();
        let limit = self.limit_item(cx);
        let usage = self
            .current_thread()
            .and_then(|thread| thread.usage)
            .filter(|(_, size)| *size > 0);
        let has_usage = usage.is_some();
        let has_limit = limit.is_some();
        row()
            .h(px(32.))
            .flex_shrink_0()
            .pl_2()
            .pr_3()
            .gap_1()
            .bg(rgb(colors.chrome))
            .border_t_1()
            .border_color(rgb(colors.row_border))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .child(
                toggle(
                    colors,
                    "toggle-threads",
                    IconName::PanelLeft,
                    "Toggle threads · ⌘ B",
                    self.threads_open,
                )
                .debug_selector(|| "toggle-threads".into())
                .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                    s.set_threads_open_from_click(!s.threads_open, !e.is_keyboard(), cx);
                })),
            )
            .when_some(self.mission_button(cx), |s, button| s.child(button))
            .when_some(self.servers_button(cx), |s, button| s.child(button))
            .child(self.remote_button(cx))
            .when_some(self.install_button(cx), |s, button| s.child(button))
            .child(div().flex_1())
            .when(working > 0, |s| {
                s.child(
                    row()
                        .gap(px(6.))
                        .child(spinner(colors))
                        .child(format!("{working} thread{} working", if working == 1 { "" } else { "s" })),
                )
                .when(has_limit || has_usage, |s| s.child(divider(colors)))
            })
            .when_some(limit, |s, item| {
                s.child(item).when(has_usage, |s| s.child(divider(colors)))
            })
            .when_some(usage, |s, (used, size)| {
                let percent = ((used as f32 / size as f32).min(1.) * 100.).round() as u64;
                s.child(
                    row()
                        .id("status-context-usage")
                        .gap_1()
                        .rounded(px(5.))
                        .px_1()
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                        .child(format!(
                            "{} / {} · {percent}%",
                            super::dashboard::fmt_tokens(used),
                            super::dashboard::fmt_tokens(size)
                        ))
                        .tooltip(|w, cx| Tooltip::new("Open context").build(w, cx))
                        .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                            s.side = Side::Context;
                            s.set_side_open_from_click(true, !e.is_keyboard(), cx);
                        })),
                )
            })
            .into_any_element()
    }

    /// The current agent's shortest usage limit window (Claude's five-hour one)
    /// in the status bar, or whichever has run out.
    fn limit_item(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        use crate::agent::LimitStatus;
        let colors = palette(cx);
        let thread = self.current_thread()?;
        let now = chrono::Utc::now().timestamp();
        // A window that has reset no longer says anything.
        let live = self.limits.get(&thread.agent)?.values().filter(|l| l.resets_at.is_none_or(|at| at > now));
        let limit = live
            .min_by_key(|l| (l.status != LimitStatus::Rejected, l.rank()))?
            .clone();
        let resets = limit.resets_at.and_then(|at| chrono::DateTime::from_timestamp(at, 0)).map(|at| {
            let at = at.with_timezone(&chrono::Local);
            if at.date_naive() == chrono::Local::now().date_naive() {
                at.format("%-I:%M %p").to_string()
            } else {
                at.format("%a %-I:%M %p").to_string()
            }
        });
        let used = limit.used.map(|u| format!("{}%", u.round() as u32));
        let (tint, mut text) = match limit.status {
            LimitStatus::Rejected => (colors.red, format!("{} limit reached", limit.short_name())),
            LimitStatus::Warning => (colors.amber, format!("{} {}", limit.short_name(), used.clone().unwrap_or_else(|| "near limit".into()))),
            LimitStatus::Allowed => (colors.muted, format!("{} {}", limit.short_name(), used.clone().unwrap_or_else(|| "OK".into()))),
        };
        if let Some(resets) = &resets {
            text.push_str(&format!(" · resets {resets}"));
        }
        let mut tip = limit.long_name();
        match (&used, limit.status) {
            (_, LimitStatus::Rejected) => tip.push_str(" reached"),
            (Some(used), _) => tip.push_str(&format!(" · {used} used")),
            (None, _) => {}
        }
        if let Some(resets) = &resets {
            tip.push_str(&format!(" · resets {resets}"));
        }
        let tip: SharedString = tip.into();
        let open = self.usage_open();
        Some(
            self.anchor(
                "usage",
                row()
                    .id("rate-limit")
                    .debug_selector(|| "rate-limit".into())
                    .gap(px(4.))
                    .px(px(6.))
                    .mx(px(-6.))
                    .rounded(px(5.))
                    .cursor_pointer()
                    .text_color(rgb(tint))
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .when(open, |s| s.bg(rgb(colors.hover)))
                    .when(limit.status != LimitStatus::Allowed, |s| s.child(icon(IconName::TriangleAlert).size(px(12.)).text_color(rgb(tint))))
                    .child(text)
                    .when(!open, |s| s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx)))
                    .on_click(
                        cx.listener(|s, e: &ClickEvent, _, cx| {
                            s.toggle_usage(!e.is_keyboard(), cx)
                        }),
                    ),
            )
            .into_any_element(),
        )
    }
}

/// The apps `path` can be opened in, then Reveal in Finder.
pub(super) fn open_with_entries(editors: &crate::editors::Editors, path: &Path, dir: bool) -> Vec<crate::menu::Entry> {
    let mut entries = editor_entries(editors, path, dir);
    entries.push(crate::menu::Entry::Separator);
    entries.push(reveal_item(editors, path));
    entries
}

/// The apps `path` can be opened in, each with its icon. A folder is offered
/// only to editors that open folders.
fn editor_entries(editors: &crate::editors::Editors, path: &Path, dir: bool) -> Vec<crate::menu::Entry> {
    use crate::menu::{Entry, Item};
    let mut entries: Vec<Entry> = editors
        .list
        .iter()
        .filter(|e| !dir || e.folders)
        .map(|editor| {
            let (app, target) = (editor.app.clone(), path.to_path_buf());
            let item = Item::new(editor.name.clone()).on_click(move |_, _| crate::editors::open(&app, &target));
            Entry::Item(match &editor.icon {
                Some(png) => item.image(png.clone()),
                None => item.icon(IconName::ExternalLink),
            })
        })
        .collect();
    if entries.is_empty() {
        entries.push(Entry::Item(Item::new("No editors found").disabled(true)));
    }
    entries
}

/// "Open with", its apps in a submenu.
pub(super) fn open_with_item(editors: &Rc<crate::editors::Editors>, path: &Path, dir: bool) -> crate::menu::Entry {
    let (editors, path) = (editors.clone(), path.to_path_buf());
    let sub: crate::menu::Builder = Rc::new(move |_: &App| editor_entries(&editors, &path, dir));
    crate::menu::Entry::Item(crate::menu::Item::new("Open with").icon(IconName::ExternalLink).submenu(sub))
}

/// "Copy link" (to the branch HEAD tracks) and "Copy permalink" (to HEAD's
/// commit), for a file in a Git repository; nothing otherwise.
fn link_entries(weak: &WeakEntity<Workspace>, path: &Path, lines: Option<(usize, usize)>, point: Point<Pixels>) -> Vec<crate::menu::Entry> {
    if !path.ancestors().skip(1).any(|dir| dir.join(".git").exists()) {
        return Vec::new();
    }
    let item = |label: &'static str, permalink: bool| {
        let (weak, path) = (weak.clone(), path.to_path_buf());
        crate::menu::Entry::Item(crate::menu::Item::new(label).icon(IconName::ExternalLink).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.copy_link(&path, lines, permalink, point, cx));
        }))
    };
    let (link, permalink) = match lines {
        Some((a, b)) if a == b => ("Copy link to line", "Copy permalink to line"),
        Some(_) => ("Copy link to lines", "Copy permalink to lines"),
        None => ("Copy link", "Copy permalink"),
    };
    vec![crate::menu::Entry::Separator, item(link, false), item(permalink, true)]
}

fn reveal_item(editors: &crate::editors::Editors, path: &Path) -> crate::menu::Entry {
    let target = path.to_path_buf();
    let item = crate::menu::Item::new("Reveal in Finder").on_click(move |_, cx| cx.reveal_path(&target));
    crate::menu::Entry::Item(match &editors.finder {
        Some(png) => item.image(png.clone()),
        None => item.icon(IconName::FolderOpen),
    })
}

#[cfg(test)]
mod thread_order_tests {
    use super::{Day, short_age, thread_order};
    use crate::model::{Block, Message, Thread};
    use crate::settings::ThreadSort;
    use chrono::TimeZone;

    fn thread(id: usize, sent: &[i64]) -> Thread {
        let mut t = Thread::new(id, 0);
        for at in sent {
            t.blocks.push(Block::User(Message { text: "hi".into(), at: Some(*at) }));
            t.mark_active(*at);
        }
        t
    }

    #[test]
    fn sorts_newest_first_and_sections_by_day() {
        let now = chrono::Local.with_ymd_and_hms(2026, 11, 21, 15, 0, 0).unwrap();
        let at = |d: u32, h: u32| chrono::Local.with_ymd_and_hms(2026, 11, d, h, 0, 0).unwrap().timestamp_millis();
        let threads = vec![
            thread(1, &[at(10, 9), at(21, 8)]), // began long ago, active this morning
            thread(2, &[at(20, 23)]),           // yesterday, late
            thread(3, &[at(21, 10)]),           // began this morning, after 1 was active
            Thread::new(4, 0),                  // empty: just made
            {
                // From before times were kept.
                let mut t = Thread::new(5, 0);
                t.blocks.push(Block::User(Message { text: "old".into(), at: None }));
                t
            },
        ];
        let ids = |sort| thread_order(&threads, sort, now).into_iter().map(|(d, i)| (d, threads[i].id)).collect::<Vec<_>>();
        assert_eq!(
            ids(ThreadSort::LastActive),
            [(Day::Today, 4), (Day::Today, 3), (Day::Today, 1), (Day::Yesterday, 2), (Day::Older, 5)]
        );
        assert_eq!(
            ids(ThreadSort::Created),
            [(Day::Today, 4), (Day::Today, 3), (Day::Yesterday, 2), (Day::Older, 1), (Day::Older, 5)]
        );
    }

    #[test]
    fn short_age_changes_units_at_each_boundary() {
        let now = 10 * 7 * 24 * 60 * 60 * 1000_i64;
        assert_eq!(short_age(now, now), "now");
        assert_eq!(short_age(now - 59_999, now), "now");
        assert_eq!(short_age(now - 60_000, now), "1m");
        assert_eq!(short_age(now - 59 * 60_000, now), "59m");
        assert_eq!(short_age(now - 60 * 60_000, now), "1h");
        assert_eq!(short_age(now - 24 * 60 * 60_000, now), "1d");
        assert_eq!(short_age(now - 7 * 24 * 60 * 60_000, now), "1w");
        assert_eq!(short_age(now + 1, now), "now");
    }
}
