//! The pinned chat tab: the thread's transcript above the composer.
use super::ui::*;
use super::*;
use crate::{
    agent::{Answer, Kind, QuestionKind, Status},
    icons::Glyph,
    menu::{Entry, Item},
    model::{Ask, AskOutcome, Permission, ToolCall},
};
use gpui_component::{Icon, IconName, Rope, input::{DocumentColorProvider, Input}, tooltip::Tooltip};
use lsp_types::{Color, ColorInformation, Position, Range};
use std::{
    collections::{BTreeSet, HashMap},
    rc::Rc,
};

/// The transcript and composer share one readable column.
const COLUMN: f32 = 760.;
const CHAT_DROP: &str = "chat-file-drop";
/// How much of a tool's output an opened tool call shows: the end, where results are.
const TOOL_OUTPUT_LINES: usize = 200;
use super::mentions::{ID_MARKER as FILE_ID_MARKER, MARKER as FILE_MARKER};

/// Stable, independently measured pieces of a transcript. Activity runs are a
/// single row so folding does not turn a long tool stream into hundreds of
/// list items.
#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) enum TranscriptRow {
    Block {
        index: usize,
        footer: Option<CopyFooter>,
    },
    Activity {
        start: usize,
        end: usize,
        live: bool,
    },
    Summary {
        start: usize,
        end: usize,
        expanded: bool,
    },
    Queued(usize),
    Working,
    Problem,
    Changes,
}

impl TranscriptRow {
    fn block(self) -> Option<usize> {
        match self {
            Self::Block { index, .. } => Some(index),
            Self::Activity { start, .. } | Self::Summary { start, .. } => Some(start),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct TranscriptPlanKey {
    thread: usize,
    revision: u64,
    blocks: usize,
    activity: ActivityMode,
    summary_revision: u64,
    queued: usize,
    state: ThreadState,
    has_problem: bool,
}

/// Presentation data that must remain stable while a virtual list scrolls.
/// The list itself retains only a shared pointer to rows, avoiding full-history
/// scans for prompt dots and block-to-row lookups on every redraw.
pub(super) struct TranscriptPlan {
    pub(super) rows: Rc<Vec<TranscriptRow>>,
    pub(super) prompts: Rc<Vec<(usize, String)>>,
    pub(super) block_rows: Rc<HashMap<usize, usize>>,
}

#[derive(Default)]
pub(super) struct TranscriptPlanCache {
    plan: Option<(TranscriptPlanKey, Rc<TranscriptPlan>)>,
}

/// The file a link points at, and the 1-based lines it names, if any:
/// `file://` URLs and paths, absolute or relative to `root`, ending in
/// `:12`, `:12:3`, `:12-20`, `#L12` or `#L12-L20`.
fn link_path(url: &str, root: Option<&Path>) -> Option<(PathBuf, Option<(usize, usize)>)> {
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let (raw, anchor) = match raw.split_once('#') {
        Some((p, a)) => (p, Some(a)),
        None => (raw, None),
    };
    let raw = raw.split('?').next().unwrap_or(raw);
    let mut raw = percent_decode(raw);
    if let Some(rest) = raw.strip_prefix("~/")
        && let Ok(home) = std::env::var("HOME")
    {
        raw = format!("{home}/{rest}");
    }
    if raw.is_empty() || raw.contains("://") {
        return None;
    }
    let resolve = |p: &str| -> PathBuf {
        let p = Path::new(p);
        match root {
            Some(root) if p.is_relative() => root.join(p),
            _ => p.to_path_buf(),
        }
    };
    let mut lines = anchor.and_then(anchor_lines);
    // A trailing `:line`, `:line:col` or `:line-line`, unless it's the file's name.
    let mut candidate = raw.as_str();
    let mut suffix = Vec::new();
    for _ in 0..2 {
        if resolve(candidate).exists() {
            break;
        }
        match candidate.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') => {
                suffix.insert(0, tail);
                candidate = head;
            }
            _ => break,
        }
    }
    if lines.is_none()
        && let Some(first) = suffix.first()
    {
        lines = line_range(first);
    }
    Some((resolve(candidate), lines))
}

/// `12` or `12-20` as a range of lines.
fn line_range(s: &str) -> Option<(usize, usize)> {
    let (a, b) = s.split_once('-').unwrap_or((s, s));
    let a: usize = a.parse().ok().filter(|&n| n > 0)?;
    let b = b.parse::<usize>().unwrap_or(a).max(a);
    Some((a, b))
}

/// GitHub's `L12` or `L12-L20` anchors.
fn anchor_lines(anchor: &str) -> Option<(usize, usize)> {
    let a = anchor.strip_prefix('L')?;
    line_range(&a.replace("-L", "-"))
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok())
        {
            out.push(b);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| s.to_string())
}

/// When something happened, as briefly as it can be told from now: the time of
/// day today, then "Yesterday", then the date.
fn clock(at_ms: i64, now: chrono::DateTime<chrono::Local>) -> String {
    use chrono::{Datelike, TimeZone};
    let Some(at) = chrono::Local.timestamp_millis_opt(at_ms).single() else { return String::new() };
    let time = at.format("%-I:%M %p");
    let (day, today) = (at.date_naive(), now.date_naive());
    if day == today {
        time.to_string()
    } else if today.pred_opt() == Some(day) {
        format!("Yesterday {time}")
    } else if day.year() == today.year() {
        format!("{} · {time}", at.format("%b %-d"))
    } else {
        format!("{} · {time}", at.format("%b %-d, %Y"))
    }
}

/// How long something took: `42s`, `3m 05s`, `1h 12m`.
fn duration(ms: u64) -> String {
    let secs = ms / 1000;
    match secs {
        0..60 => format!("{secs}s"),
        60..3600 => format!("{}m {:02}s", secs / 60, secs % 60),
        _ => format!("{}h {:02}m", secs / 3600, secs % 3600 / 60),
    }
}

/// A quiet line of metadata under a message or turn.
fn meta(colors: Palette, text: String) -> Div {
    div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child(text)
}

/// Agent thought updates often arrive as short lines separated by blank lines.
/// Empty lines are spacing, not another selectable update.
fn thought_lines(text: &str) -> Vec<SharedString> {
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| SharedString::from(line.to_string()))
        .collect::<Vec<_>>();
    if lines.is_empty() { vec![SharedString::default()] } else { lines }
}

/// Thinking and tool calls: what the activity setting folds or hides. Edits
/// that carry a diff are results, so they stay.
fn is_activity(block: &Block) -> bool {
    match block {
        Block::Thought(_) => true,
        Block::Tool(tool) => tool.diffs.is_empty(),
        _ => false,
    }
}

/// Each run of consecutive activity blocks, as `start..end`.
fn activity_runs(blocks: &[Block]) -> Vec<std::ops::Range<usize>> {
    let mut runs = Vec::new();
    let mut start = None;
    for (i, block) in blocks.iter().enumerate() {
        match (is_activity(block), start) {
            (true, None) => start = Some(i),
            (false, Some(s)) => {
                runs.push(s..i);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        runs.push(s..blocks.len());
    }
    runs
}

fn assistant_turn_markdown(blocks: &[Block], start: usize, end: usize) -> String {
    blocks[start..end]
        .iter()
        .filter_map(|block| match block {
            Block::Text(text) => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n")
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
pub(super) struct CopyFooter {
    render_at: usize,
    start: usize,
    end: usize,
}

/// Copy footer positions for modern marker-delimited and older prompt-delimited
/// transcripts. Older replies before the first marker remain separate; a
/// completed turn's recorded duration identifies its first timed prompt.
fn copy_footers(blocks: &[Block], active: bool) -> Vec<CopyFooter> {
    let mut footers = Vec::new();
    let Some(first_marker) = blocks
        .iter()
        .position(|block| matches!(block, Block::TurnEnded { .. }))
    else {
        return legacy_copy_footers(blocks, 0, blocks.len(), !active);
    };
    let Block::TurnEnded { at, worked_ms } = &blocks[first_marker] else {
        unreachable!()
    };
    let began = at.saturating_sub(*worked_ms as i64);
    let first_turn_start = blocks[..first_marker]
        .iter()
        .position(|block| matches!(block, Block::User(message) if message.at.is_some_and(|sent| sent >= began.saturating_sub(1_000) && sent <= *at)))
        .unwrap_or(0);

    footers.extend(legacy_copy_footers(blocks, 0, first_turn_start, true));
    let mut turn_start = first_turn_start;

    for (index, block) in blocks.iter().enumerate().skip(first_marker) {
        let Block::TurnEnded { .. } = block else {
            continue;
        };
        if blocks[turn_start..index]
            .iter()
            .any(|block| matches!(block, Block::Text(_)))
        {
            footers.push(CopyFooter {
                render_at: index,
                start: turn_start,
                end: index,
            });
        }
        turn_start = index + 1;
    }

    footers
}

/// Prompt-delimited replies in history saved before turn markers existed.
fn legacy_copy_footers(
    blocks: &[Block],
    start: usize,
    end: usize,
    complete: bool,
) -> Vec<CopyFooter> {
    let mut footers = Vec::new();
    let mut reply_start = start;
    let mut last_text = None;

    for (index, block) in blocks[start..end].iter().enumerate() {
        let index = start + index;
        match block {
            Block::User(_) => {
                if let Some(text_end) = last_text {
                    footers.push(CopyFooter {
                        render_at: text_end,
                        start: reply_start,
                        end: text_end + 1,
                    });
                }
                reply_start = index + 1;
                last_text = None;
            }
            Block::Text(_) => last_text = Some(index),
            _ => {}
        }
    }
    if complete && let Some(text_end) = last_text {
        footers.push(CopyFooter {
            render_at: text_end,
            start: reply_start,
            end: text_end + 1,
        });
    }
    footers
}

fn activity_rail(colors: Palette, children: Vec<AnyElement>) -> Div {
    col()
        .ml(px(7.))
        .pl(px(14.))
        .my(px(2.))
        .gap(px(2.))
        .border_l_1()
        .border_color(rgb(colors.row_border))
        .children(children)
}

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

/// One line for a run of activity, in the order things first happened:
/// "Ran 5 commands, read 4 files", "Read md.rs, ran 8 commands, 1 failed".
fn activity_summary(blocks: &[Block]) -> String {
    #[derive(PartialEq)]
    enum Part {
        Thought,
        Tool(Kind),
    }
    let mut parts: Vec<(Part, usize)> = Vec::new();
    let mut read: Option<String> = None;
    let mut failed = 0;
    for block in blocks {
        let part = match block {
            Block::Thought(_) => Part::Thought,
            Block::Tool(tool) => {
                if tool.status == Status::Failed {
                    failed += 1;
                }
                match tool.kind {
                    Kind::Think => Part::Thought,
                    Kind::Read => {
                        read = tool.locations.first().and_then(|p| p.file_name()).map(|n| n.to_string_lossy().into_owned());
                        Part::Tool(Kind::Read)
                    }
                    Kind::Search | Kind::Execute | Kind::Fetch => Part::Tool(tool.kind),
                    _ => Part::Tool(Kind::Other),
                }
            }
            _ => continue,
        };
        match parts.iter_mut().find(|(p, _)| *p == part) {
            Some((_, n)) => *n += 1,
            None => parts.push((part, 1)),
        }
    }
    let count = |n: usize, one: &str, many: &str| format!("{n} {}", if n == 1 { one } else { many });
    let mut words: Vec<String> = parts
        .into_iter()
        .map(|(part, n)| match part {
            Part::Thought => "thought".to_string(),
            Part::Tool(Kind::Read) => match (n, &read) {
                (1, Some(name)) => format!("read {name}"),
                _ => format!("read {}", count(n, "file", "files")),
            },
            Part::Tool(Kind::Search) => format!("ran {}", count(n, "search", "searches")),
            Part::Tool(Kind::Execute) => format!("ran {}", count(n, "command", "commands")),
            Part::Tool(Kind::Fetch) => format!("fetched {}", count(n, "page", "pages")),
            Part::Tool(_) => format!("used {}", count(n, "tool", "tools")),
        })
        .collect();
    if failed > 0 {
        words.push(format!("{failed} failed"));
    }
    let mut line = words.join(", ");
    if let Some(first) = line.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    line
}

fn dropped_paths(paths: &[PathBuf], root: Option<&Path>, mentions: &mut Vec<FileMention>, window: &Window) -> String {
    let added = paths
        .iter()
        .map(|path| super::mentions::fit(super::mentions::path_mention(path, root), window))
        .collect::<Vec<_>>();
    let mut text = added.iter().map(|mention| mention.token.as_str()).collect::<Vec<_>>().join(" ");
    mentions.extend(added);
    if !text.is_empty() {
        text.push(' ');
    }
    text
}

/// What a mention becomes when the composer's text leaves it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mentions {
    /// Its name, as in a thread's title.
    Names,
    /// Its path, so the agent knows where the file is.
    Paths,
    /// A chip link the transcript draws as it looked in the composer.
    Chips,
}

/// Backslash-escape what Markdown would otherwise read as syntax.
fn escape_markdown(text: &str) -> String {
    text.chars().fold(String::new(), |mut out, c| {
        if matches!(c, '\\' | '`' | '*' | '_' | '[' | ']' | '<' | '>') {
            out.push('\\');
        }
        out.push(c);
        out
    })
}

/// Remove only control characters belonging to a chip token. User text may
/// legitimately contain zero-width characters, so an identity payload is
/// stripped only after the chip's own delimiter.
fn strip_file_markers(text: &str) -> String {
    let mut clean = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if FILE_MARKER.starts_with(c) {
            continue;
        }
        if FILE_ID_MARKER.starts_with(c) {
            while chars
                .peek()
                .is_some_and(|c| ('\u{fe00}'..='\u{fe0f}').contains(c))
            {
                chars.next();
            }
            continue;
        }
        clean.push(c);
    }
    clean
}

pub(super) fn replace_file_mentions(text: &str, mentions: &[FileMention], mode: Mentions) -> String {
    let mut occurrences = mentions
        .iter()
        .flat_map(|mention| {
            text.match_indices(&mention.token)
                .map(move |(start, _)| (start..start + mention.token.len(), mention))
        })
        .collect::<Vec<_>>();
    occurrences.sort_by_key(|(range, _)| range.start);

    let mut replaced = String::with_capacity(text.len());
    let mut cursor = 0;
    for (range, mention) in occurrences {
        if range.start < cursor {
            continue;
        }
        replaced.push_str(&text[cursor..range.start]);
        match mode {
            Mentions::Names => replaced.push_str(&mention.label),
            Mentions::Paths => replaced.push_str(&mention.sent),
            Mentions::Chips => replaced.push_str(&format!(
                "[{}](<chip:{}|{}>)",
                escape_markdown(&mention.label),
                mention.icon,
                mention.reference.replace(['<', '>', '\n'], "")
            )),
        }
        cursor = range.end;
    }
    replaced.push_str(&text[cursor..]);
    // If a token was partially edited, do not leak its invisible delimiters or
    // occurrence identity into a prompt, title, or transcript.
    strip_file_markers(&replaced)
}

pub(super) fn lsp_position(text: &str, offset: usize) -> Position {
    let before = &text[..offset];
    let line = before.bytes().filter(|byte| *byte == b'\n').count() as u32;
    let column = before.rsplit_once('\n').map_or(before, |(_, line)| line).encode_utf16().count() as u32;
    Position::new(line, column)
}

/// Uses the input's document-color hook to paint dropped basenames like inline
/// chips. The full path never enters the rendered text.
pub(super) struct FileMentionColors(Rc<RefCell<Vec<FileMention>>>);

impl FileMentionColors {
    pub(super) fn new(mentions: Rc<RefCell<Vec<FileMention>>>) -> Self {
        Self(mentions)
    }
}

impl DocumentColorProvider for FileMentionColors {
    fn document_colors(&self, text: &Rope, _: &mut Window, cx: &mut App) -> Task<anyhow::Result<Vec<ColorInformation>>> {
        let text = text.to_string();
        let color = palette(cx).hover;
        let color = Color {
            red: ((color >> 16) & 0xff) as f32 / 255.,
            green: ((color >> 8) & 0xff) as f32 / 255.,
            blue: (color & 0xff) as f32 / 255.,
            alpha: 1.,
        };
        let mut colors = Vec::new();
        let mut seen = HashSet::new();
        for mention in self.0.borrow().iter() {
            if !seen.insert(mention.token.clone()) {
                continue;
            }
            for (start, _) in text.match_indices(&mention.token) {
                let start = start + FILE_MARKER.len();
                let end = start + mention.token.len() - FILE_MARKER.len() * 2;
                colors.push(ColorInformation { range: Range::new(lsp_position(&text, start), lsp_position(&text, end)), color });
            }
        }
        Task::ready(Ok(colors))
    }
}

/// A quiet control in the composer's footer: glyph and current value.
fn option(colors: Palette, id: &'static str, glyph: impl Into<Icon>, text: impl Into<SharedString>, tip: &'static str) -> Stateful<Div> {
    row()
        .id(id)
        .h(px(26.))
        .max_w(px(200.))
        .px(px(8.))
        .gap(px(5.))
        .rounded(px(7.))
        .text_size(px(crate::theme::scaled_ui(12.)))
        .text_color(rgb(colors.muted))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
        .active(|s| s.pt(px(1.)).opacity(0.85))
        .child(icon(glyph).size(px(13.)))
        .child(div().truncate().child(text.into()))
        .tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
}

/// A menu of everything a session setting can be, the current value checked.
/// Descriptions are left out where the names say enough, as for models.
pub(super) fn choices(setting: &Setting, weak: WeakEntity<Workspace>, describe: bool) -> Vec<Entry> {
    let mut entries = vec![Entry::Label(setting.name.clone().into())];
    for choice in &setting.choices {
        let (weak, id, value) = (weak.clone(), setting.id.clone(), choice.id.clone());
        let mut item = Item::new(choice.name.clone()).checked(choice.id == setting.current).on_click(move |_, cx| {
            let _ = weak.update(cx, |s, cx| s.set_setting(id.clone(), value.clone(), cx));
        });
        if describe && let Some(detail) = &choice.detail {
            item = item.description(detail.clone());
        }
        entries.push(Entry::Item(item));
    }
    entries
}

impl Workspace {
    /// Dropped or pasted files and folders, as chips at the caret.
    fn insert_dropped_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        self.activate_pending_draft(window, cx);
        let root = self.current_project().path.as_deref();
        let text = dropped_paths(paths, root, &mut self.file_mentions.borrow_mut(), window);
        if text.is_empty() {
            return;
        }
        self.composer.update(cx, |input, cx| {
            // No range means the active selection, or the caret when it is empty.
            input.replace_text_in_range(None, &text, window, cx);
            input.focus(window, cx);
        });
    }

    /// Files copied in Finder go into the message as chips, as if dropped. An
    /// image on the clipboard goes in as a chip for a copy of it in the images
    /// folder, unless the text beside it is what was meant.
    fn paste_image(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let files = crate::pasteboard::files();
        if !files.is_empty() {
            self.insert_dropped_paths(&files, window, cx);
            return true;
        }
        let text = cx.read_from_clipboard().and_then(|item| item.text());
        if text.as_deref().is_some_and(crate::pasteboard::prefers_text) {
            return false;
        }
        let Some(path) = crate::pasteboard::image(cx).and_then(|(bytes, ext)| crate::agent::store_image(&bytes, ext)) else {
            return false;
        };
        let added = super::mentions::mention("Pasted image", super::mentions::sent_path(&path, None), super::mentions::icon_path(&path, false));
        self.insert_mention(added, window, cx);
        true
    }

    /// Put a snippet's chip at the composer's caret, on the chat tab.
    pub(super) fn insert_mention(&mut self, added: FileMention, window: &mut Window, cx: &mut Context<Self>) {
        self.activate_pending_draft(window, cx);
        // Every mention token has its own invisible identity, so same-label
        // snippets and files keep their clean labels without swapping payloads.
        let added = super::mentions::fit(added, window);
        let token = format!("{} ", added.token);
        self.file_mentions.borrow_mut().push(added);
        self.active = 0;
        self.composer.update(cx, |input, cx| {
            input.replace_text_in_range(None, &token, window, cx);
            input.focus(window, cx);
        });
        cx.notify();
    }

    /// ⌘ L: add the selected lines of a file or diff, or else the transcript's
    /// selected text, to the message being written.
    pub(super) fn add_to_chat(&mut self, _: &AddToChat, window: &mut Window, cx: &mut Context<Self>) {
        let added = match self.line_selection.take().or_else(|| self.code_text_lines()) {
            Some(lines) => self.lines_mention(&lines),
            None => self.selection.borrow().text().filter(|t| !t.trim().is_empty()).map(|t| super::mentions::quote_mention(&t)),
        };
        self.selection.borrow_mut().clear();
        self.code_text.borrow_mut().clear();
        match added {
            Some(added) => self.insert_mention(added, window, cx),
            None => cx.notify(),
        }
    }

    /// The floating "Add to chat" button over a selection.
    pub(super) fn add_to_chat_button(&self, id: &'static str, cx: &mut Context<Self>) -> Stateful<Div> {
        let colors = palette(cx);
        row()
            .id(id)
            .occlude()
            .h(px(26.))
            .px_2()
            .gap_2()
            .rounded(px(6.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .shadow_md()
            .cursor_pointer()
            .font_family(crate::theme::ui_font())
            .text_size(px(crate::theme::scaled_ui(12.)))
            .hover(|s| s.bg(rgb(colors.hover)))
            .child(icon(IconName::Plus).size(px(12.)))
            .child("Add to chat")
            .child(div().text_color(rgb(colors.quiet)).child("⌘ L"))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(|s, _, window, cx| s.add_to_chat(&AddToChat, window, cx)))
    }

    /// What you sent, rendered as Markdown with mentions as chips, as it looked when typed.
    fn user_block(
        &self,
        colors: Palette,
        thread: usize,
        block: usize,
        message: &crate::model::Message,
        now: chrono::DateTime<chrono::Local>,
        on_link: &md::OnLink,
        cx: &mut Context<Self>,
    ) -> Div {
        let copy_id = ElementId::from(SharedString::from(format!("copy-user-{thread}-{block}")));
        let copied = md::recently_copied(&copy_id);
        let bubble = div()
            .max_w(relative(0.82))
            .px_4()
            .py(px(10.))
            .rounded(px(18.))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.selected))
            .child(md::render(
                SharedString::from(format!("user-{thread}-{block}")),
                &message.text,
                md::Breaks::Hard,
                colors,
                mono(),
                px(crate::theme::mono_size()),
                Some((self.selection.clone(), block)),
                Some(on_link.clone()),
            ));
        col()
            .group(SharedString::from(format!("user-msg-{thread}-{block}")))
            .w_full()
            .items_end()
            .mt_3()
            .mb_1()
            .gap_1()
            .child(bubble)
            .child(
                row()
                    .h(px(22.))
                    .gap_1()
                    .px_2()
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet))
                    .child(
                        row()
                            .id(copy_id.clone())
                            .size(px(22.))
                            .justify_center()
                            .rounded(px(5.))
                            .cursor_pointer()
                            .when(!copied, |s| {
                                s.opacity(0.).group_hover(
                                    SharedString::from(format!("user-msg-{thread}-{block}")),
                                    |s| s.opacity(1.),
                                )
                            })
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .child(
                                icon(if copied {
                                    IconName::Check
                                } else {
                                    IconName::Copy
                                })
                                .size(px(12.5))
                                .text_color(rgb(if copied { colors.green } else { colors.quiet })),
                            )
                            .tooltip(|w, cx| Tooltip::new("Copy prompt").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| {
                                if let Some(Block::User(message)) = s
                                    .current_thread()
                                    .and_then(|thread| thread.blocks.get(block))
                                {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        message.text.to_string(),
                                    ));
                                    md::mark_copied(copy_id.clone(), cx);
                                }
                            })),
                    )
                    .when_some(message.at, |s, at| s.child(meta(colors, clock(at, now)))),
            )
    }

    fn queued_block(&self, colors: Palette, n: usize, text: &SharedString) -> Div {
        col()
            .w_full()
            .items_end()
            .mt_2()
            .child(
                col()
                    .max_w(relative(0.82))
                    .px_4()
                    .py(px(10.))
                    .gap_1()
                    .rounded(px(16.))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .bg(rgb(colors.panel))
                    .child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("Queued"))
                    .child(md::render(SharedString::from(format!("queued-{n}")), text, md::Breaks::Hard, colors, mono(), px(crate::theme::mono_size()), None, None)),
            )
    }

    /// Thought progress stays one row tall. Each short vertical marker stands
    /// for one update; hovering a marker makes its update the persistent one.
    fn thought_block(&self, colors: Palette, thread: usize, block: usize, text: &str, cx: &mut Context<Self>) -> Div {
        let lines = thought_lines(text);
        let key = (thread, block);
        let selected = self
            .thought_selection
            .get(&key)
            .copied()
            .unwrap_or(lines.len() - 1)
            .min(lines.len() - 1);
        let mut markers = row().h(px(12.)).gap(px(2.)).flex_shrink_0();
        for i in 0..lines.len() {
            markers = markers.child(
                row()
                    .id(SharedString::from(format!("thought-{thread}-{block}-{i}")))
                    .w(px(5.))
                    .h_full()
                    .justify_center()
                    .cursor_pointer()
                    .child(
                        div()
                            .w(px(2.))
                            .h_full()
                            .rounded_full()
                            .bg(rgb(if i == selected { colors.muted } else { colors.border })),
                    )
                    .on_mouse_move(cx.listener(move |s, _, _, cx| {
                        if s.thought_selection.get(&key).copied() != Some(i) {
                            s.thought_selection.insert(key, i);
                            cx.notify();
                        }
                    })),
            );
        }
        row()
            .h(px(22.))
            .gap(px(6.))
            .items_center()
            .text_size(px(crate::theme::scaled_ui(11.5)))
            .text_color(rgb(colors.quiet))
            .child(markers)
            .child(one_line(lines[selected].clone(), 19.).flex_1().min_w_0())
    }

    /// A file path as a mono name and a quiet folder, relative to the project:
    /// as wide as it needs, up to `max`, past which it ends in an ellipsis.
    fn path_label(&self, window: &Window, colors: Palette, path: &Path, max: Pixels) -> Div {
        let relative = self.current_project().relative(path).to_string_lossy().into_owned();
        let (name, dir) = split_path(&relative);
        let shown = if dir.is_empty() {
            name.to_string()
        } else {
            format!("{name}  {dir}")
        };
        let size = crate::theme::scaled_mono(11.);
        let width = (text_width_in(window, &shown, size, mono()) + px(2.)).min(max);
        let dir = (!dir.is_empty()).then(|| {
            (
                SharedString::from(dir.to_string()),
                Hsla::from(rgb(colors.quiet)),
            )
        });
        line_with_detail(name.to_string(), dir, 18.)
            .w(width)
            .flex_initial()
            .min_w_0()
            .font_family(mono())
            .text_size(px(size))
    }

    /// One line per tool call: what ran, on what, and how it went. A call that
    /// edited files gets a line per file instead, each opening its diff.
    fn tool_block(&self, window: &Window, colors: Palette, thread: usize, index: usize, tool: &ToolCall, cx: &mut Context<Self>) -> Div {
        let (glyph, verb): (Icon, _) = match tool.kind {
            Kind::Think => (Glyph::Brain.into(), "Thought"),
            Kind::Read => (Glyph::FileText.into(), "Read"),
            Kind::Search => (IconName::Search.into(), "Searched"),
            Kind::Execute => (Glyph::Terminal.into(), ""),
            Kind::Edit => (Glyph::Pencil.into(), "Edited"),
            Kind::Delete => (IconName::Delete.into(), "Deleted"),
            Kind::Move => (Glyph::FileText.into(), "Moved"),
            Kind::Fetch => (IconName::Globe.into(), "Fetched"),
            Kind::Other => (Glyph::Plug.into(), "Used"),
        };
        let mark = |glyph: Icon| match tool.status {
            Status::Running => spinner(colors).into_any_element(),
            Status::Failed => icon(IconName::CircleX)
                .size(px(12.))
                .text_color(rgb(colors.red))
                .into_any_element(),
            Status::Pending => icon(glyph)
                .size(px(12.))
                .text_color(rgb(colors.quiet))
                .into_any_element(),
            Status::Done => icon(glyph)
                .size(px(12.))
                .text_color(rgb(if tool.kind == Kind::Edit { colors.amber } else { colors.quiet }))
                .into_any_element(),
        };
        if !tool.diffs.is_empty() {
            let mut lines = col();
            for (i, diff) in tool.diffs.iter().enumerate() {
                let (adds, dels) = crate::model::count(diff.old.as_deref().unwrap_or(""), &diff.new);
                let path = diff.path.clone();
                lines = lines.child(
                    row()
                        .id(("edit", index * 1000 + i))
                        .h(px(22.))
                        .px(px(6.))
                        .gap(px(6.))
                        .rounded(px(6.))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child(mark(Glyph::Pencil.into()))
                        .child(div().text_color(rgb(colors.muted)).child(match (tool.status, diff.old.is_some()) {
                            (Status::Pending, _) => "Wants to edit",
                            (Status::Failed, _) => "Didn't edit",
                            (_, false) => "Created",
                            _ => "Edited",
                        }))
                        .child(self.path_label(window, colors, &diff.path, px(COLUMN - 240.)))
                        .child(stat(colors, adds as u32, dels as u32))
                        .on_mouse_down(MouseButton::Right, {
                            let path = path.clone();
                            cx.listener(move |s, e: &MouseDownEvent, window, cx| s.diff_menu(path.clone(), e.position, window, cx))
                        })
                        .on_click(cx.listener(move |s, _, _, cx| s.open(TabKind::Diff(path.clone()), cx))),
                );
            }
            return lines;
        }
        // Command output and the like: its last line says how the call went.
        // Images it returned are drawn, not shown as their markdown.
        let (output, pictures) = output_images(&tool.output);
        let output = output.trim_end();
        let detail = match output.lines().last().map(str::trim).filter(|l| !l.is_empty()) {
            Some(last) => last.to_string(),
            None if pictures.len() == 1 => "1 image".to_string(),
            None if !pictures.is_empty() => format!("{} images", pictures.len()),
            None => String::new(),
        };
        let key = (thread, index);
        let open = self.open_tools.contains(&key);
        // Thoughts are prose; everything else names a command, file or query.
        let prose = tool.kind == Kind::Think;
        let group = SharedString::from(format!("tool-{thread}-{index}"));
        let line = row()
            .id(("tool", index))
            .group(group.clone())
            .h(px(22.))
            .px(px(6.))
            .gap(px(6.))
            .rounded(px(6.))
            .text_size(px(crate::theme::scaled_ui(11.5)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)))
            .when(open, |s| s.bg(rgb(colors.hover)))
            .child(mark(glyph))
            .when(!verb.is_empty(), |s| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(colors.quiet))
                        .child(verb),
                )
            })
            .child(
                line_with_detail(
                    tool.title.clone(),
                    (!detail.is_empty() && (open || tool.status == Status::Failed))
                        .then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                    18.,
                )
                .flex_1()
                .min_w_0()
                .text_color(rgb(if open { colors.text } else { colors.muted }))
                .when(!prose, |s| {
                    s.font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(11.)))
                }),
            )
            // The chevron shows on hover, and stays while the call is open.
            .child(
                div()
                    .flex_shrink_0()
                    .when(!open, |s| s.opacity(0.).group_hover(group, |s| s.opacity(1.)))
                    .child(icon(if open { IconName::ChevronDown } else { IconName::ChevronRight }).size(px(12.)).text_color(rgb(colors.quiet))),
            )
            .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                if !s.open_tools.remove(&key) {
                    s.open_tools.insert(key);
                    if !e.is_keyboard() {
                        let motion_id = s.next_motion_action();
                        s.tool_detail_motion.insert(key, motion_id);
                    }
                } else {
                    s.tool_detail_motion.remove(&key);
                }
                cx.notify();
            }));
        if !open {
            return div().child(line);
        }
        // Opened: the whole command, wrapped, and what it printed.
        let mut lines = output.lines().map(super::syntax::expand_tabs).collect::<Vec<_>>();
        let hidden = lines.len().saturating_sub(TOOL_OUTPUT_LINES);
        lines.drain(..hidden);
        let motion_id = self.tool_detail_motion.get(&key).copied();
        let surface =
            if motion_id.is_some_and(super::MotionAction::active) && !crate::motion::reduced() {
                crate::motion::Surface::Accordion
            } else {
                crate::motion::Surface::Instant
            };
        col().child(line).child(
            crate::motion::entrance(
                SharedString::from(format!(
                    "tool-detail-{thread}-{index}-{}",
                    motion_id.map_or(0, super::MotionAction::id)
                )),
                true,
                surface,
                col()
                    .mt_1()
                    .mb_2()
                    .ml(px(20.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .bg(rgb(colors.panel))
                    .overflow_hidden()
                    .child(
                        div()
                            .px_3()
                            .py_2()
                            .text_size(px(crate::theme::scaled_ui(11.5)))
                            .line_height(relative(1.5))
                            .when(!prose, |s| {
                                s.font_family(mono())
                                    .text_size(px(crate::theme::mono_size()))
                            })
                            .child(tool.title.clone()),
                    )
                    .when(!lines.is_empty(), |s| {
                        s.child(
                            div()
                                .id(("tool-output", index))
                                .max_h(px(260.))
                                .overflow_scroll()
                                .px_3()
                                .py_2()
                                .border_t_1()
                                .border_color(rgb(colors.row_border))
                                .font_family(mono())
                                .text_size(px(crate::theme::mono_size()))
                                .line_height(relative(1.5))
                                .text_color(rgb(colors.muted))
                                .when(hidden > 0, |s| {
                                    s.child(
                                        div()
                                            .text_color(rgb(colors.quiet))
                                            .child(format!("… {hidden} earlier lines")),
                                    )
                                })
                                .children(
                                    lines
                                        .into_iter()
                                        .map(|l| div().whitespace_nowrap().min_h(px(4.)).child(l)),
                                ),
                        )
                    })
                    .when(!pictures.is_empty(), |s| {
                        s.child(
                            div()
                                .flex()
                                .flex_wrap()
                                .gap_2()
                                .px_3()
                                .py_2()
                                .border_t_1()
                                .border_color(rgb(colors.row_border))
                                .children(pictures.into_iter().enumerate().map(|(n, path)| {
                                    let open = path.clone();
                                    div()
                                        .id(("tool-image", index * 100 + n))
                                        .w(px(TOOL_IMAGE.0))
                                        .h(px(TOOL_IMAGE.1))
                                        .rounded(px(5.))
                                        .overflow_hidden()
                                        .border_1()
                                        .border_color(rgb(colors.border))
                                        .bg(rgb(colors.background))
                                        .cursor_pointer()
                                        .hover(|s| s.border_color(rgb(colors.quiet)))
                                        .tooltip({
                                            let tip = super::tilde(&path);
                                            move |w, cx| Tooltip::new(tip.clone()).build(w, cx)
                                        })
                                        .child(img(path).size_full().object_fit(ObjectFit::Contain))
                                        .on_click(cx.listener(move |s, _, _, cx| {
                                            s.open(TabKind::File(open.clone()), cx)
                                        }))
                                })),
                        )
                    }),
            )
            .started_at(
                motion_id.map_or_else(std::time::Instant::now, super::MotionAction::started_at),
            ),
        )
    }

    /// An agent that isn't signed in: what is wrong, and the command that fixes
    /// it in a code block, so it can be copied.
    fn sign_in_block(&self, colors: Palette, thread: usize, index: usize, agent: &str, command: Option<&str>) -> Div {
        let steps = match command {
            Some(_) => "Run this in a terminal (⌃ `), finish signing in in your browser, then send your message again.",
            None => "Sign in with its own command-line tool, then send your message again.",
        };
        row()
            .items_start()
            .py(px(4.))
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .child(row().h(px(19.)).child(icon(IconName::Info).size(px(13.)).text_color(rgb(colors.quiet))))
            .child(
                col()
                    .flex_1()
                    .min_w_0()
                    .gap(px(6.))
                    .child(div().line_height(relative(1.5)).child(format!("{agent} isn't signed in. {steps}")))
                    .children(command.map(|command| {
                        md::render(
                            SharedString::from(format!("sign-in-{thread}-{index}")),
                            &format!("```sh\n{command}\n```"),
                            md::Breaks::Hard,
                            colors,
                            mono(),
                            px(crate::theme::mono_size()),
                            Some((self.selection.clone(), index)),
                            None,
                        )
                    })),
            )
    }

    /// A run of thinking and tool calls folded into one line; clicking it
    /// shows them in place.
    fn summary_line(&self, colors: Palette, thread: usize, start: usize, line: String, cx: &mut Context<Self>) -> Div {
        let key = (thread, start);
        let open = self.open_summaries.contains(&key);
        div().child(
            row()
                .id(SharedString::from(format!("summary-{thread}-{start}")))
                .h(px(22.))
                .gap(px(6.))
                .text_size(px(crate::theme::scaled_ui(12.)))
                .text_color(rgb(colors.quiet))
                .cursor_pointer()
                .hover(|s| s.text_color(rgb(colors.muted)))
                .child(
                    icon(Glyph::Terminal)
                        .size(px(12.))
                        .text_color(rgb(colors.quiet)),
                )
                .child(div().whitespace_nowrap().child(line))
                .child(
                    icon(if open {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(11.))
                    .flex_shrink_0(),
                )
                .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                    if !s.open_summaries.remove(&key) {
                        s.open_summaries.insert(key);
                        if !e.is_keyboard() {
                            let motion_id = s.next_motion_action();
                            s.summary_detail_motion.insert(key, motion_id);
                        }
                    } else {
                        s.summary_detail_motion.remove(&key);
                    }
                    s.transcript_summary_revision
                        .set(s.transcript_summary_revision.get().wrapping_add(1));
                    cx.notify();
                })),
        )
    }

    fn assistant_footer(
        &self,
        colors: Palette,
        thread: usize,
        footer: CopyFooter,
        at: Option<(i64, u64)>,
        now: chrono::DateTime<chrono::Local>,
        cx: &mut Context<Self>,
    ) -> Div {
        let copy_id = ElementId::from(SharedString::from(format!(
            "copy-assistant-{thread}-{}",
            footer.end
        )));
        let copied = md::recently_copied(&copy_id);
        row()
            .h(px(24.))
            .mt_1()
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(11.5)))
            .text_color(rgb(colors.quiet))
            .child(
                row()
                    .id(copy_id.clone())
                    .h(px(24.))
                    .px(px(5.))
                    .gap_1()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .child(
                        icon(if copied {
                            IconName::Check
                        } else {
                            IconName::Copy
                        })
                        .size(px(12.5))
                        .text_color(rgb(if copied {
                            colors.green
                        } else {
                            colors.quiet
                        })),
                    )
                    .child(if copied { "Copied" } else { "Copy" })
                    .on_click(cx.listener(move |s, _, _, cx| {
                        if let Some(blocks) = s.current_thread().map(|thread| &thread.blocks)
                            && footer.start <= footer.end
                            && footer.end <= blocks.len()
                        {
                            cx.write_to_clipboard(ClipboardItem::new_string(
                                assistant_turn_markdown(blocks, footer.start, footer.end),
                            ));
                            md::mark_copied(copy_id.clone(), cx);
                        }
                    })),
            )
            .when_some(at, |s, (at, worked_ms)| {
                s.child(format!(
                    "{} · Worked for {}",
                    clock(at, now),
                    duration(worked_ms)
                ))
            })
    }

    fn working_header(&self, colors: Palette, ready: bool) -> Stateful<Div> {
        row()
            .id("working-header")
            .h(px(28.))
            .gap_2()
            .text_size(px(crate::theme::scaled_ui(12.5)))
            .text_color(rgb(colors.muted))
            .child(spinner(colors))
            .child(if ready {
                "Working…"
            } else {
                "Starting the agent…"
            })
            .child(
                div()
                    .text_color(rgb(colors.quiet))
                    .child("esc to interrupt"),
            )
    }

    fn activity_rail_for(
        &self,
        window: &Window,
        colors: Palette,
        thread: usize,
        start: usize,
        end: usize,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut children = Vec::new();

        for (offset, block) in self.current_thread().expect("active thread").blocks[start..end]
            .iter()
            .enumerate()
        {
            let index = start + offset;
            let child = match block {
                Block::Thought(text) => self
                    .thought_block(colors, thread, index, text, cx)
                    .into_any_element(),
                Block::Tool(tool) => self
                    .tool_block(window, colors, thread, index, tool, cx)
                    .into_any_element(),
                _ => continue,
            };
            children.push(child);
        }

        activity_rail(colors, children)
    }

    /// The agent asking before it acts: the question and one button per answer.
    fn permission_block(&self, colors: Palette, permission: &Permission, cx: &mut Context<Self>) -> Div {
        let id = permission.id;
        let mut actions = row().gap_2();
        for (i, Answer { id: answer, name, allow }) in permission.answers.iter().enumerate() {
            let (answer, name, allow) = (answer.clone(), name.clone(), *allow);
            actions = actions.child(
                row()
                    .id(SharedString::from(format!("answer-{id}-{i}")))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .cursor_pointer()
                    .map(|s| {
                        // The first way to say yes is the one to reach for.
                        if allow && i == 0 {
                            s.bg(rgb(colors.blue))
                                .text_color(rgb(colors.primary_text))
                                .font_weight(FontWeight::MEDIUM)
                                .hover(|s| s.opacity(0.9))
                        } else {
                            s.border_1().border_color(rgb(colors.border)).hover(|s| s.bg(rgb(colors.hover)))
                        }
                    })
                    .child(name.clone())
                    .on_click(cx.listener(move |s, _, _, cx| s.answer(id, Some((answer.clone(), name.clone())), cx))),
            );
        }
        let waiting = permission.chosen.is_none();
        card(colors)
            .my_1()
            .when(waiting, |s| s.border_color(rgb(colors.blue)))
            .child(
                row()
                    .min_h(px(40.))
                    .pl_3()
                    .pr_2()
                    .py(px(6.))
                    .gap_2()
                    .child(icon(Glyph::ShieldCheck).text_color(rgb(if waiting { colors.blue } else { colors.quiet })))
                    .child(div().flex_1().min_w_0().truncate().when(!waiting, |s| s.text_color(rgb(colors.muted))).child(permission.title.clone()))
                    .map(|s| match &permission.chosen {
                        None => s.child(actions),
                        Some(chosen) => s.child(label(colors, chosen.clone()).pr_1()),
                    }),
            )
    }

    /// The agent's questions: one-of and many-of choices, yes or no, and
    /// typed answers, sent together. Once settled, the answers given.
    fn ask_block(&self, window: &Window, colors: Palette, thread: usize, ask: &Ask, cx: &mut Context<Self>) -> Div {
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
                        (format!("Answered · {}", answers[0].1), Some(answers))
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
                    .child(div().flex_1().min_w_0().truncate().child(summary_text))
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
        let header = row()
            .items_start()
            .gap_2()
            .child(row().h(px(20.)).child(icon(Glyph::Message).text_color(rgb(colors.blue))))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .line_height(relative(1.5))
                    .child(ask.message.clone()),
            );
        let mut body = col().px_3().py(px(8.)).gap(px(10.)).child(header);
        let several = ask.questions.len() > 1;
        for (qi, q) in ask.questions.iter().enumerate() {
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
                                    s.ask_cursor = Some((thread, id, qi, n));
                                    s.ask_focus.focus(window);
                                    s.pick(id, field.clone(), value.clone(), cx)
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
                                    s.ask_cursor = Some((thread, id, qi, n));
                                    s.ask_focus.focus(window);
                                    s.pick(id, field.clone(), value.into(), cx)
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
        body = body.child(
            row()
                .pl(px(22.))
                .gap_2()
                .child(button("Submit", true).on_click(cx.listener(move |s, _, _, cx| s.reply(id, false, cx))))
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

    /// What a finished turn left behind, with the way into reviewing it.
    fn changes_card(&self, colors: Palette, files: usize, adds: usize, dels: usize, cx: &mut Context<Self>) -> Div {
        card(colors).rounded(px(10.)).mt_2().child(
            row()
                .h(px(40.))
                .pl_3()
                .pr_2()
                .gap_2()
                .child(icon(Glyph::FileDiff).text_color(rgb(colors.amber)))
                .child(div().font_weight(FontWeight::MEDIUM).child(format!("{files} file{} changed", if files == 1 { "" } else { "s" })))
                .child(stat(colors, adds as u32, dels as u32))
                .child(div().flex_1())
                .child(
                    row()
                        .id("review-changes")
                        .h(px(26.))
                        .px(px(10.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(colors.hover)))
                        .child("Review changes")
                        .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                            s.side = Side::Changes;
                            s.set_side_open_from_click(true, !e.is_keyboard(), cx);
                        })),
                ),
        )
    }

    fn composer_view(&self, colors: Palette, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> Div {
        let empty = self.composer.read(cx).value().trim().is_empty();
        let busy = thread.state.busy();
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        // The composer sits low in the window, so its menus open upward.
        let agent = self.popover_trigger(
            "agent",
            option(colors, "agent-button", self.agent_glyph(thread.agent), self.agent_name(thread).to_string(), "Agent"),
            Corner::BottomRight,
            260.,
            None,
            |s, weak, _| {
                let started = s.current_thread().is_some_and(|t| !t.blocks.is_empty());
                let current = s.current_thread().map(|t| t.agent);
                let can_hand_off = s.current_thread().is_some_and(Thread::can_hand_off);
                let label = match (started, can_hand_off) {
                    (true, true) => "Hand off to",
                    (true, false) => "Handoff available between turns",
                    (false, _) => "Agent",
                };
                let mut entries = vec![Entry::Label(label.into())];
                for (i, spec) in s.settings.agents.iter().enumerate() {
                    let weak = weak.clone();
                    let signed_out = s.agent_auth(i) == crate::agent::AuthStatus::SignedOut;
                    let mut item = Item::new(spec.name.clone())
                        .icon(super::chrome::agent_glyph(Some(spec)))
                        .checked(current == Some(i))
                        .disabled(signed_out || (started && (current == Some(i) || !can_hand_off)))
                        .on_click(move |window, cx| {
                            let _ = weak.update(cx, |s, cx| s.request_agent_switch(i, window, cx));
                        });
                    if signed_out {
                        item = item.detail("Not signed in");
                    }
                    entries.push(Entry::Item(item));
                }
                entries
            },
            cx,
        );
        // Whatever the agent lets a session change shows up here, and applies mid-thread.
        let setting = |role: Role, anchor: &'static str, button: &'static str, glyph: Icon, corner: Corner, tip: &'static str, describe: bool, cx: &mut Context<Self>| {
            let setting = thread.settings.iter().find(|s| s.role == role)?;
            Some(self.popover_trigger(
                anchor,
                option(colors, button, glyph, setting.current_name().to_string(), tip),
                corner,
                300.,
                None,
                move |s, weak, _| s.setting(role).map(|setting| choices(setting, weak, describe)).unwrap_or_default(),
                cx,
            ))
        };
        let mode = setting(Role::Mode, "mode", "mode-button", Glyph::ShieldCheck.into(), Corner::BottomLeft, "How much the agent may do before asking", true, cx);
        let model = setting(Role::Model, "model", "model-button", Glyph::Sparkle.into(), Corner::BottomRight, "Model", false, cx);
        // Effort is a scale, so it gets a slider rather than a list.
        let effort = thread.settings.iter().find(|s| s.role == Role::Effort).map(|setting| {
            self.anchor(
                "effort",
                option(colors, "effort-button", Glyph::Gauge, setting.current_name().to_string(), "Reasoning effort")
                    .when(self.effort_open, |s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                        if s.dismissed.take().is_some_and(|(a, at)| a == "effort" && at.elapsed() < Duration::from_millis(400)) {
                            return;
                        }
                        s.effort_open = !s.effort_open;
                        s.effort_motion =
                            (s.effort_open && !e.is_keyboard()).then(|| s.next_motion_action());
                        cx.notify();
                    })),
            )
        });
        let stop = busy.then(|| {
            row()
                .id("stop")
                .size(px(30.))
                .ml_1()
                .flex_shrink_0()
                .justify_center()
                .rounded_full()
                .bg(rgb(colors.text))
                .text_color(rgb(colors.background))
                .cursor_pointer()
                .hover(|s| s.opacity(0.9))
                .child(icon(Glyph::Stop).size(px(12.)))
                .tooltip(|w, cx| Tooltip::new("Stop · esc").build(w, cx))
                .on_click(cx.listener(|s, _, _, cx| s.stop(cx)))
        });
        // An interrupted thread with nothing typed offers to carry on instead.
        let resume = empty && thread.interrupted();
        let primary_send = row()
            .id("send")
            .flex_shrink_0()
            .justify_center()
            .when(busy, |s| s.h(px(30.)).w(px(68.)).px_2().gap(px(5.)).text_size(px(crate::theme::scaled_ui(12.))))
            .when(!busy, |s| s.size(px(30.)).rounded_full())
            .map(|s| {
                if busy {
                    s.text_color(rgb(if empty { colors.quiet } else { colors.primary_text }))
                } else if empty && !resume {
                    s.bg(rgb(colors.hover)).text_color(rgb(colors.quiet))
                } else {
                    s.bg(rgb(colors.blue)).text_color(rgb(colors.primary_text)).cursor_pointer()
                        .hover(|s| s.opacity(0.9))
                        .active(|s| s.pt(px(1.)).opacity(0.8))
                }
            })
            .map(|s| {
                if busy {
                    s.child("Queue")
                } else if resume {
                    s.child(icon(Glyph::Play).size(px(12.)))
                } else {
                    s.child(icon(IconName::ArrowUp))
                }
            })
            .tooltip(move |w, cx| {
                let tip = if resume {
                    "Continue · ↵"
                } else if !busy {
                    "Send · ↵"
                } else {
                    "Queue after this turn · ↵"
                };
                Tooltip::new(format!(
                    "{tip}\nStart or continue list · ⇧↵\nPlain newline · ⌥↵\nNumber lines · ⌘⇧7 · Move point · ⌥⇧↑↓"
                ))
                .build(w, cx)
            })
            .on_click(cx.listener(|s, _, w, cx| s.submit(&Submit, w, cx)));
        let send = if busy {
            let thread_id = thread.id;
            let menu = self.popover_trigger(
                "send-actions",
                row()
                    .id("send-actions")
                    .debug_selector(|| "send-actions".into())
                    .size(px(30.))
                    .flex_shrink_0()
                    .justify_center()
                    .border_l_1()
                    .border_color(rgb(if empty {
                        colors.border
                    } else {
                        colors.primary_text
                    }))
                    .text_color(rgb(if empty {
                        colors.quiet
                    } else {
                        colors.primary_text
                    }))
                    .map(|s| {
                        if empty {
                            s
                        } else {
                            s.cursor_pointer().hover(|s| s.bg(rgb(colors.blue_tint)))
                        }
                    })
                    .child(icon(IconName::ChevronDown).size(px(12.))),
                Corner::BottomRight,
                250.,
                None,
                move |s, weak, cx| {
                    let draft_empty = s.composer.read(cx).value().trim().is_empty();
                    let can_steer = s
                        .current_thread()
                        .filter(|t| t.id == thread_id)
                        .is_some_and(Thread::can_steer_now);
                    let steer_detail = if draft_empty {
                        "Write a message first"
                    } else if !can_steer {
                        "Available while the agent is ready and working"
                    } else {
                        "⌘↵"
                    };
                    let queue = weak.clone();
                    let steer = weak.clone();
                    vec![
                        Entry::Item(
                            Item::new("Queue after this turn")
                                .detail("↵")
                                .disabled(draft_empty)
                                .on_click(move |window, cx| {
                                    let _ = queue.update(cx, |s, cx| {
                                        if s.current_thread().is_some_and(|t| t.id == thread_id) {
                                            s.submit_composer(false, window, cx);
                                        }
                                    });
                                }),
                        ),
                        Entry::Item(
                            Item::new("Steer now")
                                .detail(steer_detail)
                                .disabled(draft_empty || !can_steer)
                                .on_click(move |window, cx| {
                                    let _ = steer.update(cx, |s, cx| {
                                        if s.current_thread().is_some_and(|t| t.id == thread_id) {
                                            s.submit_composer(true, window, cx);
                                        }
                                    });
                                }),
                        ),
                    ]
                },
                cx,
            );
            row()
                .id("send-split")
                .ml_1()
                .flex_shrink_0()
                .rounded_full()
                .overflow_hidden()
                .bg(rgb(if empty { colors.hover } else { colors.blue }))
                .child(primary_send)
                .child(menu)
                .into_any_element()
        } else {
            primary_send.ml_1().into_any_element()
        };
        // Soft floating card centered beneath the transcript.
        let composer = col()
            .w_full()
            .max_w(px(COLUMN))
            .mx_auto()
            .min_h(px(90.))
            .rounded(px(16.))
            .border_1()
            .border_color(if focused {
                Hsla::from(rgb(colors.blue)).opacity(0.45)
            } else {
                rgb(colors.border).into()
            })
            .bg(rgb(colors.panel))
            .shadow_md()
            .group_drag_over::<ExternalPaths>(CHAT_DROP, move |s| {
                s.bg(rgb(colors.blue_tint)).border_color(rgb(colors.blue))
            })
            // Ahead of the input's own paste, which only knows text.
            .capture_action(cx.listener(|s, _: &gpui_component::input::Paste, window, cx| {
                if s.paste_image(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(
                div().key_context("Composer").flex_1().px(px(16.)).pt(px(14.)).pb(px(6.)).child(
                    // No padding of its own, so its text starts at its top-left and chips land true.
                    div().relative().child(Input::new(&self.composer).appearance(false).p_0()).child(self.chip_overlay(colors)),
                ),
            )
            .child(
                row()
                    .h(px(38.))
                    .px(px(10.))
                    .pb(px(4.))
                    .gap(px(2.))
                    .children(mode)
                    .when(thread.session.is_some() && !thread.ready, |s| {
                        s.child(row().px(px(7.)).gap(px(6.)).text_size(px(crate::theme::scaled_ui(12.))).text_color(rgb(colors.quiet)).child(spinner(colors)).child("Connecting…"))
                    })
                    .child(div().flex_1())
                    .child(agent)
                    .children(model)
                    .children(effort)
                    .children(stop)
                    .child(send),
            );
        let composer = self.with_command_menu(composer, colors, window, cx);
        let composer = self.with_mention_menu(composer, colors, window, cx);
        div().w_full().px_5().pb_4().pt_2().child(composer)
    }

    /// Clicking a link in the transcript: web links go to the browser, paths to
    /// the project's files (agents link them as `src/x.rs`, `src/x.rs:12` or
    /// `file:///…`, or just write them), opened in a tab beside the chat.
    /// ⌘-click shows the path in Finder instead.
    fn link_opener(&self, cx: &mut Context<Self>) -> md::OnLink {
        let root = self.current_project().path.clone();
        let this = cx.entity().downgrade();
        std::rc::Rc::new(move |url: &str, window: &mut Window, cx: &mut App| {
            if md::is_web(url) {
                return cx.open_url(url);
            }
            match link_path(url, root.as_deref()) {
                Some((path, _)) if window.modifiers().platform && path.exists() => cx.reveal_path(&path),
                Some((path, lines)) if path.is_file() => {
                    this.update(cx, |s, cx| s.open_at(path, lines, cx)).ok();
                }
                Some((path, _)) if path.exists() => cx.reveal_path(&path),
                // Some other app's scheme, such as `vscode://` or `zed://`.
                _ if url.contains("://") => cx.open_url(url),
                _ => {}
            }
        })
    }

    fn build_transcript_plan(&self, thread: &Thread) -> TranscriptPlan {
        let completed_end = thread.active_turn_start().unwrap_or(thread.blocks.len());
        let footers: HashMap<usize, CopyFooter> =
            copy_footers(&thread.blocks[..completed_end], false)
                .into_iter()
                .map(|footer| (footer.render_at, footer))
                .collect();
        let mode = self.settings.activity;
        let mut folded = HashMap::new();
        if mode != ActivityMode::Visible {
            for run in activity_runs(&thread.blocks) {
                if run.end < thread.blocks.len()
                    || !thread.is_active()
                    || mode == ActivityMode::Hidden
                {
                    folded.insert(run.start, run.end);
                }
            }
        }

        let mut rows = Vec::new();
        let mut skip_until = 0;
        for (index, block) in thread.blocks.iter().enumerate() {
            if index < skip_until {
                continue;
            }
            if let Some(&end) = folded.get(&index) {
                if mode == ActivityMode::Hidden {
                    skip_until = end;
                    continue;
                }
                rows.push(TranscriptRow::Summary {
                    start: index,
                    end,
                    expanded: self.open_summaries.contains(&(thread.id, index)),
                });
                skip_until = end;
                continue;
            }
            if is_activity(block) {
                let end = thread.blocks[index..]
                    .iter()
                    .position(|block| !is_activity(block))
                    .map_or(thread.blocks.len(), |offset| index + offset);
                rows.push(TranscriptRow::Activity {
                    start: index,
                    end,
                    live: end == thread.blocks.len() && thread.state == ThreadState::Running,
                });
                skip_until = end;
                continue;
            }
            rows.push(TranscriptRow::Block {
                index,
                footer: footers.get(&index).copied(),
            });
        }
        rows.extend((0..thread.queued.len()).map(TranscriptRow::Queued));
        if thread.state == ThreadState::Running
            && (mode == ActivityMode::Hidden || !thread.blocks.last().is_some_and(is_activity))
        {
            rows.push(TranscriptRow::Working);
        }
        if thread.problem.is_some() {
            rows.push(TranscriptRow::Problem);
        }
        if thread.state == ThreadState::Done
            && thread.blocks.iter().any(|block| matches!(block, Block::Tool(tool) if tool.status == Status::Done && !tool.diffs.is_empty()))
        {
            rows.push(TranscriptRow::Changes);
        }
        let prompts = thread
            .blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                Block::User(message) => {
                    let line = message
                        .text
                        .lines()
                        .find(|line| !line.trim().is_empty())
                        .unwrap_or("")
                        .trim();
                    let preview = if line.chars().count() > 48 {
                        format!("{}…", line.chars().take(48).collect::<String>())
                    } else if line.is_empty() {
                        "Prompt".into()
                    } else {
                        line.to_string()
                    };
                    Some((index, preview))
                }
                _ => None,
            })
            .collect();
        let block_rows = rows
            .iter()
            .enumerate()
            .filter_map(|(row, spec)| spec.block().map(|block| (block, row)))
            .collect();
        TranscriptPlan {
            rows: Rc::new(rows),
            prompts: Rc::new(prompts),
            block_rows: Rc::new(block_rows),
        }
    }

    fn transcript_plan(&self, thread: &Thread) -> (Rc<TranscriptPlan>, bool) {
        let key = TranscriptPlanKey {
            thread: thread.id,
            revision: thread.transcript_revision(),
            blocks: thread.blocks.len(),
            activity: self.settings.activity,
            summary_revision: self.transcript_summary_revision.get(),
            queued: thread.queued.len(),
            state: thread.state,
            has_problem: thread.problem.is_some(),
        };
        let mut cache = self.transcript_plan.borrow_mut();
        if let Some((cached_key, plan)) = &cache.plan
            && *cached_key == key
        {
            return (plan.clone(), false);
        }
        let plan = Rc::new(self.build_transcript_plan(thread));
        cache.plan = Some((key, plan.clone()));
        (plan, true)
    }

    pub(super) fn transcript_row_for_block(&self, block: usize) -> Option<usize> {
        let thread = self.current_thread()?;
        let (plan, changed) = self.transcript_plan(thread);
        if changed {
            self.sync_transcript_logical(thread, plan.rows.as_ref());
        }
        plan.block_rows.get(&block).copied()
    }

    fn sync_transcript_logical(&self, thread: &Thread, rows: &[TranscriptRow]) {
        let mut selection = self.selection.borrow_mut();
        selection.begin_transcript_sync(thread.id);
        let mut shown = BTreeSet::new();
        for row in rows {
            let Some(index) = row.block() else { continue };
            let source = match thread.blocks.get(index) {
                Some(Block::User(message)) => Some((message.text.as_ref(), false)),
                Some(Block::Text(text)) => Some((text.trim(), false)),
                Some(Block::SignIn {
                    command: Some(command),
                    ..
                }) => Some((command.as_str(), true)),
                _ => None,
            };
            let Some((source, fenced)) = source else {
                continue;
            };
            shown.insert(index);
            let unchanged = if fenced {
                selection.transcript_fenced_source_matches(index, source)
            } else {
                selection.transcript_source_matches(index, source)
            };
            if unchanged {
                continue;
            }
            let source = if fenced {
                format!("```sh\n{source}\n```")
            } else {
                source.to_string()
            };
            #[cfg(test)]
            {
                self.transcript_probe.borrow_mut().logical_markdown_parses += 1;
            }
            selection.update_transcript_block(
                index,
                source.clone(),
                md::logical_segments(&source, md::Breaks::Hard),
            );
        }
        selection.finish_transcript_sync(&shown);
    }

    #[cfg(test)]
    pub(super) fn transcript_render_probe(&self) -> super::transcript::TranscriptRenderProbe {
        self.transcript_probe.borrow().clone()
    }

    fn render_transcript_row(
        &self,
        row_spec: TranscriptRow,
        window: &Window,
        colors: Palette,
        now: chrono::DateTime<chrono::Local>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(thread) = self.current_thread() else {
            return div().into_any_element();
        };
        let on_link = self.link_opener(cx);
        match row_spec {
            TranscriptRow::Activity { start, end, live } => {
                let mut content = col();
                if live {
                    content = content.child(self.working_header(colors, thread.ready));
                }
                content
                    .child(self.activity_rail_for(window, colors, thread.id, start, end, cx))
                    .into_any_element()
            }
            TranscriptRow::Summary {
                start,
                end,
                expanded,
            } => {
                let mut content = col().child(self.summary_line(
                    colors,
                    thread.id,
                    start,
                    activity_summary(&thread.blocks[start..end]),
                    cx,
                ));
                if expanded {
                    content = content
                        .child(self.activity_rail_for(window, colors, thread.id, start, end, cx));
                }
                content.into_any_element()
            }
            TranscriptRow::Block { index, footer } => {
                let Some(block) = thread.blocks.get(index) else {
                    return div().into_any_element();
                };
                let content = match block {
                    Block::User(message) => self
                        .user_block(colors, thread.id, index, message, now, &on_link, cx)
                        .into_any_element(),
                    Block::TurnEnded { at, worked_ms } => footer.map_or_else(
                        || {
                            row()
                                .h(px(22.))
                                .child(meta(
                                    colors,
                                    format!(
                                        "Worked for {} · {}",
                                        duration(*worked_ms),
                                        clock(*at, now)
                                    ),
                                ))
                                .into_any_element()
                        },
                        |footer| {
                            self.assistant_footer(
                                colors,
                                thread.id,
                                footer,
                                Some((*at, *worked_ms)),
                                now,
                                cx,
                            )
                            .into_any_element()
                        },
                    ),
                    Block::Text(text) => div()
                        .debug_selector(move || format!("prompt-text-{index}"))
                        .py(px(5.))
                        .child(md::render(
                            SharedString::from(format!("md-{}-{index}", thread.id)),
                            text.trim(),
                            md::Breaks::Hard,
                            colors,
                            mono(),
                            px(crate::theme::mono_size()),
                            Some((self.selection.clone(), index)),
                            Some(on_link.clone()),
                        ))
                        .into_any_element(),
                    Block::Thought(text) => self
                        .thought_block(colors, thread.id, index, text, cx)
                        .into_any_element(),
                    Block::Tool(tool) => self
                        .tool_block(window, colors, thread.id, index, tool, cx)
                        .into_any_element(),
                    Block::Permission(permission) => self
                        .permission_block(colors, permission, cx)
                        .into_any_element(),
                    Block::Ask(ask) => self
                        .ask_block(window, colors, thread.id, ask, cx)
                        .into_any_element(),
                    Block::Notice(text) => row()
                        .items_start()
                        .py(px(4.))
                        .gap_2()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .text_color(rgb(colors.muted))
                        .child(
                            row().h(px(19.)).child(
                                icon(IconName::Info)
                                    .size(px(13.))
                                    .text_color(rgb(colors.quiet)),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_height(relative(1.5))
                                .child(text.clone()),
                        )
                        .into_any_element(),
                    Block::SignIn { agent, command } => self
                        .sign_in_block(colors, thread.id, index, agent, command.as_deref())
                        .into_any_element(),
                    Block::Handoff { from, to, .. } => row()
                        .py(px(6.))
                        .gap_2()
                        .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
                        .child(meta(colors, format!("Handed off from {from} to {to}")))
                        .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
                        .into_any_element(),
                };
                if let Some(footer) = footer
                    && !matches!(block, Block::TurnEnded { .. })
                {
                    return col()
                        .child(content)
                        .child(self.assistant_footer(colors, thread.id, footer, None, now, cx))
                        .into_any_element();
                }
                content
            }
            TranscriptRow::Queued(index) => thread.queued.get(index).map_or_else(
                || div().into_any_element(),
                |queued| {
                    self.queued_block(colors, index, &queued.shown)
                        .into_any_element()
                },
            ),
            TranscriptRow::Working => self.working_header(colors, thread.ready).into_any_element(),
            TranscriptRow::Problem => thread.problem.as_ref().map_or_else(
                || div().into_any_element(),
                |problem| {
                    row()
                        .items_start()
                        .py(px(4.))
                        .gap_2()
                        .text_size(px(crate::theme::scaled_ui(12.5)))
                        .child(
                            row().h(px(19.)).child(
                                icon(IconName::TriangleAlert)
                                    .size(px(13.))
                                    .text_color(rgb(colors.red)),
                            ),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .line_height(relative(1.5))
                                .child(problem.clone()),
                        )
                        .into_any_element()
                },
            ),
            TranscriptRow::Changes => {
                let changes = thread.changes();
                let (adds, dels) = changes.iter().fold((0, 0), |(adds, dels), change| {
                    (adds + change.adds, dels + change.dels)
                });
                self.changes_card(colors, changes.len(), adds, dels, cx)
                    .into_any_element()
            }
        }
    }

    pub(super) fn chat_view(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let colors = palette(cx);
        let Some(thread) = self.current_thread() else {
            return empty(colors, Glyph::Message, "No thread selected", "Pick a thread on the left, or start a new one with ⌘ N.").into_any_element();
        };
        // The column gets its width in pixels, from the last frame's bounds. With a
        // percentage width GPUI sized the column before its text had wrapped, so the
        // scroll range stopped short of the last lines.
        let available = self.transcript.bounds().size.width;
        // ScrollHandle bounds are from the previous layout. Repaint this pane
        // once after its width changes, so the pixel-sized transcript column
        // remeasures after either widening or narrowing.
        let this = cx.weak_entity();
        window.on_next_frame(move |_, cx| {
            let _ = this.update(cx, |s, cx| {
                if s.transcript.bounds().size.width != available {
                    cx.notify();
                }
            });
        });
        // Where the selection was last painted, for its "Add to chat" button,
        // before text records where it lands this time.
        let selection_ends = {
            let selection = self.selection.borrow();
            (!selection.is_empty() && !selection.dragging).then(|| selection.ends())
        };
        #[cfg(test)]
        {
            let peak_rich_rows_built = self.transcript_probe.borrow().peak_rich_rows_built;
            *self.transcript_probe.borrow_mut() = super::transcript::TranscriptRenderProbe {
                peak_rich_rows_built,
                ..Default::default()
            };
        }
        let (plan, plan_changed) = self.transcript_plan(thread);
        let prompts = plan.prompts.clone();
        let active_prompt = if prompts.is_empty() {
            None
        } else if self.follow {
            Some(prompts.len() - 1)
        } else {
            let view = self.transcript.bounds();
            let threshold = view.top() + view.size.height * 0.4;
            let first_row = self.transcript.first_visible_row();
            let selection = self.selection.borrow();
            let mut active = prompts
                .partition_point(|(block, _)| {
                    plan.block_rows
                        .get(block)
                        .is_some_and(|row| *row <= first_row)
                })
                .saturating_sub(1);
            for (idx, (block, _)) in prompts.iter().enumerate().skip(active + 1) {
                let row = plan.block_rows.get(block).copied().unwrap_or(usize::MAX);
                let Some(top) = selection.block_top(*block) else {
                    // Rows after the first visible one are ordered; the first
                    // unpainted prompt is beyond this virtual viewport.
                    if row > first_row {
                        break;
                    }
                    continue;
                };
                if top > threshold {
                    break;
                }
                active = idx;
            }
            Some(active)
        };
        let rows = plan.rows.clone();
        if plan_changed {
            // Logical source records must be current before find/reveal resolves
            // against them, but steady scroll frames need neither full scan.
            self.sync_transcript_logical(thread, rows.as_ref());
        }
        // Built before the segments are forgotten: it counts matches in them.
        let find_bar = self.thread_find_open.then(|| self.thread_find_bar(colors, cx));
        // A picked search result is found among them too.
        self.resolve_reveal(window, colors);
        self.selection.borrow_mut().begin_virtual_frame();
        let show_rail = !prompts.is_empty() && (available == px(0.) || available >= px(520.));
        let compact_rail = show_rail && (available == px(0.) || available < px(COLUMN + 56.));
        let row_count = rows.len();
        #[cfg(test)]
        {
            self.transcript_probe.borrow_mut().total_rows = row_count;
        }
        let thread_changed = self.transcript.sync_thread(thread.id, row_count);
        self.transcript.remeasure_for_geometry(
            self.transcript.bounds().size.width,
            px(crate::theme::scaled_ui(12.)),
        );
        {
            let mut bound = self.transcript_bound_rows.borrow_mut();
            let rows_changed = bound.as_ref().is_none_or(|old| !Rc::ptr_eq(old, &rows));
            if !thread_changed
                && rows_changed
                && let Some(previous) = bound.as_deref()
                && previous.as_slice() != rows.as_ref()
            {
                let prefix = previous
                    .iter()
                    .zip(rows.iter())
                    .take_while(|(old, new)| old == new)
                    .count();
                let suffix = previous[prefix..]
                    .iter()
                    .rev()
                    .zip(rows[prefix..].iter().rev())
                    .take_while(|(old, new)| old == new)
                    .count();
                let old_end = previous.len() - suffix;
                self.transcript.sync_rows(row_count, prefix..old_end);
            }
            if thread_changed || rows_changed {
                *bound = Some(rows.clone());
            }
        }
        if self.follow && self.holding_transcript.is_none() {
            self.transcript.scroll_to_bottom();
        }
        let row_state = self.transcript.state();
        let workspace = cx.entity().clone();
        let rows_for_render = rows;
        let initial_measurement_rows = self.transcript.initial_measurement_rows();
        let left_padding = if compact_rail { 34. } else { 20. };
        #[cfg(test)]
        let probe = self.transcript_probe.clone();
        let now = chrono::Local::now();
        let list = gpui::list(row_state, move |index, window, app| {
            let Some(row) = rows_for_render.get(index).copied() else {
                return div().into_any_element();
            };
            if initial_measurement_rows.get() > 0 {
                initial_measurement_rows.set(initial_measurement_rows.get() - 1);
                return div().w_full().h(px(64.)).into_any_element();
            }
            #[cfg(test)]
            {
                let mut probe = probe.borrow_mut();
                probe.built_rows.push(index);
                if let Some(block) = row.block() {
                    probe.built_block_ids.push(block);
                }
                probe.peak_rich_rows_built = probe.peak_rich_rows_built.max(probe.built_rows.len());
            }
            div()
                .w_full()
                .pl(px(left_padding))
                .pr_5()
                .pt(px(if index == 0 { 12. } else { 4. }))
                .pb(px(if index + 1 == rows_for_render.len() {
                    20.
                } else {
                    4.
                }))
                .child(div().w_full().max_w(px(COLUMN)).mx_auto().child(
                    workspace.update(app, |workspace, cx| {
                        workspace.render_transcript_row(row, window, colors, now, cx)
                    }),
                ))
                .into_any_element()
        })
        .size_full();
        let transcript = if thread.blocks.is_empty() && thread.problem.is_none() {
            col()
                .flex_1()
                .size_full()
                .items_center()
                .justify_center()
                .p_6()
                .child(super::retro_mac::RetroMac::new(colors, self.composer.read(cx).value()))
                .child(
                    col()
                        .mt_4()
                        .gap_1()
                        .items_center()
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .text_color(rgb(colors.muted))
                        .child(format!(
                            "{} · {}",
                            self.current_project().name,
                            self.agent_name(thread)
                        ))
                        .child(
                            row()
                                .gap_2()
                                .text_size(px(crate::theme::scaled_ui(11.)))
                                .text_color(rgb(colors.quiet))
                                .child("@ to mention files")
                                .child("·")
                                .child("/ for commands")
                                .child("·")
                                .child("⌃` for terminal"),
                        ),
                )
                .into_any_element()
        } else {
            let transcript = div()
                .id("transcript")
                .size_full()
                // A sideways swipe belongs to the code block under it. Unrestricted,
                // gpui turns a purely sideways delta into an up-and-down one here,
                // and the transcript jumps away from the block being scrolled.
                .map(|mut d| {
                    d.style().restrict_scroll_to_axis = Some(true);
                    d
                })
                // Any scroll up lets go of the end; reaching it again takes hold.
                .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, _| {
                    s.smooth_scroll_generation = s.smooth_scroll_generation.wrapping_add(1);
                    let dy = e.delta.pixel_delta(px(16.)).y;
                    if dy > px(0.) {
                        s.follow = false;
                    } else if dy < px(0.) {
                        let end = -s.transcript.max_offset().height;
                        s.follow = s.transcript.offset().y + dy <= end + px(2.);
                    }
                }))
                // Dragging over text selects it; ⌘ C copies it.
                .on_mouse_down(MouseButton::Left, cx.listener(|s, e: &MouseDownEvent, window, cx| {
                    s.line_selection = None;
                    if s.selection.borrow_mut().press(e.position, e.click_count, e.modifiers.shift) {
                        // Away from the composer, so ⌘ C reaches the transcript.
                        s.focus.focus(window);
                    }
                    cx.notify();
                }))
                .on_mouse_move(cx.listener(|s, e: &MouseMoveEvent, _, cx| {
                    if e.pressed_button == Some(MouseButton::Left) && s.selection.borrow_mut().drag(e.position) {
                        cx.notify();
                    }
                }))
                .on_mouse_up(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .on_mouse_up_out(MouseButton::Left, cx.listener(|s, _, _, cx| {
                    s.selection.borrow_mut().dragging = false;
                    cx.notify();
                }))
                .child(list.mx_auto());
            // The scrollbar moves the view without wheel events: a drag that ends
            // off the end lets go of it, and one that ends at the end takes hold.
            // A click that doesn't move the view leaves `follow` as it was.
            let release = |s: &mut Self, cx: &mut Context<Self>| {
                let Some(pressed) = s.holding_transcript.take() else { return };
                let now = s.transcript.offset().y;
                if now != pressed {
                    s.follow = now <= -s.transcript.max_offset().height + px(2.);
                }
                if s.follow {
                    s.transcript.scroll_to_bottom();
                }
                cx.notify();
            };
            div()
                .relative()
                .size_full()
                .capture_any_mouse_down(cx.listener(|s, _, _, _| s.holding_transcript = Some(s.transcript.offset().y)))
                .capture_any_mouse_up(cx.listener(move |s, _, _, cx| release(s, cx)))
                .on_mouse_up_out(MouseButton::Left, cx.listener(move |s, _, _, cx| release(s, cx)))
                .child(transcript)
                .slim_vertical_scrollbar(&self.transcript.state())
                .into_any_element()
        };
        let prompt_rail = show_rail.then(|| {
            div()
                .absolute()
                .left_3()
                .top_0()
                .bottom_0()
                .flex()
                .flex_col()
                .justify_center()
                .child(
                    col()
                        .id("prompt-rail")
                        .debug_selector(|| "prompt-rail".into())
                        .gap(px(1.))
                        .children(prompts.iter().cloned().enumerate().map(
                            |(idx, (block_idx, preview))| {
                                let is_active = active_prompt == Some(idx);
                                div()
                                    .id(("prompt-dot", block_idx))
                                    .debug_selector(move || format!("prompt-dot-{block_idx}"))
                                    .w(px(12.))
                                    .h(px(10.))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .cursor_pointer()
                                    .tooltip(move |window, cx| {
                                        Tooltip::new(preview.clone()).build(window, cx)
                                    })
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        s.follow = false;
                                        let top = s.selection.borrow().block_top(block_idx);
                                        if let Some(y) = top {
                                            let view = s.transcript.bounds();
                                            let offset = s.transcript.offset();
                                            let max = s.transcript.max_offset().height;
                                            let to = (offset.y - (y - (view.top() + px(16.))))
                                                .clamp(-max, px(0.));
                                            s.scroll_transcript_smoothly(to, cx);
                                        } else if let Some(row) =
                                            s.transcript_row_for_block(block_idx)
                                        {
                                            s.transcript.reveal_row(row);
                                            cx.notify();
                                        } else {
                                            cx.notify();
                                        }
                                    }))
                                    .child(
                                        div()
                                            .size(px(5.))
                                            .rounded_full()
                                            .bg(rgb(if is_active {
                                                colors.text
                                            } else {
                                                colors.quiet
                                            }))
                                            .when(!is_active, |d| {
                                                d.opacity(0.45).hover(|d| d.opacity(0.9))
                                            }),
                                    )
                            },
                        )),
                )
        });
        col()
            .id(CHAT_DROP)
            .group(CHAT_DROP)
            .size_full()
            .debug_selector(|| CHAT_DROP.into())
            .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                s.insert_dropped_paths(paths.paths(), window, cx);
            }))
            .child(div().relative().flex_1().min_h_0().child(transcript).children(prompt_rail).children(find_bar).when_some(selection_ends, |s, (start, end)| {
                // Below the selection's last line; above its first when the end is
                // scrolled away; in the transcript's corner when both are.
                let view = self.transcript.bounds();
                let visible = |p: &Point<Pixels>| p.y >= view.top() && p.y <= view.bottom();
                let (corner, at) = match (end.filter(visible), start.filter(visible)) {
                    (Some(end), _) => (Corner::TopLeft, point(end.x, end.y + px(6.))),
                    (None, Some(start)) => (Corner::BottomLeft, point(start.x, start.y - px(6.))),
                    (None, None) => (Corner::BottomRight, view.bottom_right() - point(px(16.), px(12.))),
                };
                s.child(
                    deferred(
                        anchored()
                            .anchor(corner)
                            .position(at)
                            .snap_to_window_with_margin(px(8.))
                            .child(self.add_to_chat_button("add-selection", cx)),
                    )
                    .with_priority(1),
                )
            }))
            .child(div().flex_shrink_0().w_full().child(self.composer_view(colors, thread, window, cx)))
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn tool_output_images_are_drawn_not_listed() {
        let dir = std::env::temp_dir().join(format!("chat-tool-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("a b")).unwrap();
        let (one, two) = (dir.join("a b/one.jpg"), dir.join("two.png"));
        std::fs::write(&one, b"x").unwrap();
        std::fs::write(&two, b"x").unwrap();
        let output = format!(
            "Read /tmp/b.jpg\n\n\n![image](<{}>)\n\n![shot]({})\n![gone](/nowhere/x.png)",
            one.display(),
            two.display()
        );
        let (text, pictures) = super::output_images(&output);
        assert_eq!(pictures, [one, two]);
        assert_eq!(text, "Read /tmp/b.jpg\n\n![gone](/nowhere/x.png)", "one that isn't there stays as text");
        assert_eq!(super::output_images("plain").0, "plain");
        let _ = std::fs::remove_dir_all(dir);
    }

    use super::{
        CopyFooter, Mentions, activity_runs, activity_summary, assistant_turn_markdown,
        copy_footers, replace_file_mentions, thought_lines,
    };
    use crate::{
        agent::{Kind, Status},
        model::{Block, Message, ToolCall},
    };

    fn tool(kind: Kind, status: Status, file: Option<&str>) -> Block {
        Block::Tool(ToolCall {
            id: String::new(),
            title: "t".into(),
            kind,
            status,
            diffs: vec![],
            output: String::new(),
            locations: file.map(|f| vec![f.into()]).unwrap_or_default(),
        })
    }

    #[test]
    fn activity_runs_split_at_prose() {
        let blocks = vec![
            Block::Thought("Planning".into()),
            tool(Kind::Read, Status::Done, None),
            Block::Text("Found it".into()),
            tool(Kind::Execute, Status::Done, None),
        ];
        assert_eq!(activity_runs(&blocks), [0..2, 3..4]);
    }

    #[test]
    fn turn_copy_keeps_steered_prompts_inside_the_turn() {
        let blocks = vec![
            Block::User(Message {
                text: "Prompt".into(),
                at: None,
            }),
            Block::Text("One ".into()),
            Block::User(Message {
                text: "Steer".into(),
                at: None,
            }),
            Block::Text("Two".into()),
            Block::TurnEnded {
                at: 1,
                worked_ms: 2,
            },
        ];
        let end = blocks.len() - 1;
        assert_eq!(assistant_turn_markdown(&blocks, 0, end), "One \n\nTwo");
        assert_eq!(
            copy_footers(&blocks, false),
            [CopyFooter {
                render_at: end,
                start: 0,
                end
            }]
        );
    }

    #[test]
    fn legacy_and_modern_replies_get_separate_footers() {
        let blocks = vec![
            Block::User(Message {
                text: "One".into(),
                at: Some(1_000),
            }),
            Block::Text("Answer one".into()),
            Block::User(Message {
                text: "Two".into(),
                at: Some(2_000),
            }),
            Block::Text("Answer two".into()),
            Block::User(Message {
                text: "Modern".into(),
                at: Some(10_000),
            }),
            Block::Text("Modern answer".into()),
            Block::User(Message {
                text: "First steer".into(),
                at: Some(10_500),
            }),
            Block::User(Message {
                text: "Second steer".into(),
                at: Some(11_000),
            }),
            Block::Text("Steered conclusion".into()),
            Block::TurnEnded {
                at: 12_000,
                worked_ms: 2_500,
            },
        ];
        assert_eq!(
            copy_footers(&blocks, false),
            [
                CopyFooter {
                    render_at: 1,
                    start: 1,
                    end: 2
                },
                CopyFooter {
                    render_at: 3,
                    start: 3,
                    end: 4
                },
                CopyFooter {
                    render_at: 9,
                    start: 4,
                    end: 9
                },
            ]
        );

        let no_reply = [Block::User(Message {
            text: "Only prompt".into(),
            at: None,
        })];
        assert!(copy_footers(&no_reply, false).is_empty());
    }

    #[test]
    fn active_turn_cutoff_and_tool_only_turn_do_not_offer_copy() {
        let active = [
            Block::User(Message {
                text: "Prompt".into(),
                at: None,
            }),
            Block::Text("Partial".into()),
            Block::User(Message {
                text: "Steer".into(),
                at: None,
            }),
            Block::Text("Still partial".into()),
        ];
        let tool_only = [
            Block::User(Message {
                text: "Prompt".into(),
                at: None,
            }),
            tool(Kind::Execute, Status::Done, None),
            Block::TurnEnded {
                at: 1,
                worked_ms: 2,
            },
        ];

        assert!(copy_footers(&active[..0], false).is_empty());
        assert!(copy_footers(&tool_only, false).is_empty());
    }

    #[test]
    fn summaries_read_like_a_sentence() {
        let run = vec![
            tool(Kind::Execute, Status::Done, None),
            tool(Kind::Read, Status::Done, Some("/a/b.rs")),
            tool(Kind::Read, Status::Done, Some("/a/c.rs")),
            tool(Kind::Execute, Status::Failed, None),
        ];
        assert_eq!(activity_summary(&run), "Ran 2 commands, read 2 files, 1 failed");
        assert_eq!(activity_summary(&run[1..2]), "Read b.rs");
        assert_eq!(activity_summary(&[Block::Thought("x".into())]), "Thought");
    }
    use super::super::mentions::path_mention as file_mention;
    use std::path::Path;

    #[test]
    fn file_links_resolve_against_the_project() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let md = root.join("src/workspace/md.rs");
        for (url, lines) in [
            ("src/workspace/md.rs", None),
            ("src/workspace/md.rs:12", Some((12, 12))),
            ("src/workspace/md.rs:12:4", Some((12, 12))),
            ("src/workspace/md.rs:12-20", Some((12, 20))),
            ("src/workspace/md.rs#L12", Some((12, 12))),
            ("src/workspace/md.rs#L12-L20", Some((12, 20))),
        ] {
            assert_eq!(super::link_path(url, Some(root)), Some((md.clone(), lines)), "{url}");
        }
        let file_url = format!("file://{}#L3", md.display());
        assert_eq!(super::link_path(&file_url, None), Some((md.clone(), Some((3, 3)))));
        assert_eq!(super::link_path("/tmp/a%20b.txt", None), Some((std::path::PathBuf::from("/tmp/a b.txt"), None)));
        assert_eq!(super::link_path("zed://file", Some(root)), None);
    }
    #[test]
    fn dropped_project_file_shows_only_its_name_and_sends_its_path() {
        let mention = file_mention(Path::new("/project/src/main.rs"), Some(Path::new("/project")));
        assert!(!mention.token.contains("src/"));
        assert!(mention.token.contains("main.rs"));
        assert_eq!(replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Names), "main.rs");
        assert_eq!(replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Paths), "@src/main.rs");
        let chip = replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Chips);
        assert!(chip.starts_with("[main.rs](<chip:") && chip.ends_with("|@src/main.rs>)"));
    }

    #[test]
    fn dropped_external_file_sends_its_absolute_path() {
        let mention = file_mention(Path::new("/tmp/example.txt"), Some(Path::new("/project")));
        assert_eq!(replace_file_mentions(&mention.token, &[mention.clone()], Mentions::Paths), "@/tmp/example.txt");
    }

    #[test]
    fn duplicate_labels_follow_their_unique_tokens_and_user_unicode_survives() {
        let first = file_mention(Path::new("/tmp/one/main.rs"), None);
        let second = file_mention(Path::new("/tmp/two/main.rs"), None);
        assert_eq!(first.label, second.label);
        assert_ne!(first.token, second.token);

        let text = format!("{} then {}", second.token, first.token);
        assert_eq!(
            replace_file_mentions(&text, &[first, second], Mentions::Paths),
            "@/tmp/two/main.rs then @/tmp/one/main.rs"
        );
        assert_eq!(
            replace_file_mentions("می\u{200c}خواهم", &[], Mentions::Paths),
            "می\u{200c}خواهم"
        );
    }

    #[test]
    fn durations_read_briefly() {
        assert_eq!(super::duration(42_900), "42s");
        assert_eq!(super::duration(185_000), "3m 05s");
        assert_eq!(super::duration(4_320_000), "1h 12m");
    }

    #[test]
    fn thought_updates_ignore_spacing_lines() {
        let lines = thought_lines("Planning\n\n  Designing  \n\r\nRefining\n");
        assert_eq!(lines, ["Planning", "Designing", "Refining"]);
    }
}

/// How big an image a tool returned is drawn when its call is opened.
const TOOL_IMAGE: (f32, f32) = (180., 120.);

/// A tool's output without the lines that are just an image, `![alt](<path>)`
/// or `![alt](path)` to a file here, and those images' paths in order.
fn output_images(output: &str) -> (String, Vec<std::path::PathBuf>) {
    let mut pictures = Vec::new();
    let mut rest = Vec::new();
    for line in output.lines() {
        match image_line(line.trim()) {
            Some(path) => pictures.push(path),
            None => rest.push(line),
        }
    }
    if pictures.is_empty() {
        return (output.to_string(), pictures);
    }
    // Drop the blank lines left around where the images were.
    let text = rest.join("\n");
    let mut text = text.trim().to_string();
    while text.contains("\n\n\n") {
        text = text.replace("\n\n\n", "\n\n");
    }
    (text, pictures)
}

fn image_line(line: &str) -> Option<std::path::PathBuf> {
    let rest = line.strip_prefix("![")?;
    let (_, target) = rest.split_once("](")?;
    let target = target.strip_suffix(')')?;
    let target = target.strip_prefix('<').and_then(|t| t.strip_suffix('>')).unwrap_or(target);
    let target = target.strip_prefix("file://").unwrap_or(target);
    let path = std::path::PathBuf::from(target);
    (path.is_absolute() && path.is_file()).then_some(path)
}
