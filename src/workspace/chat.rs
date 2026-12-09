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
/// A queued message being dragged to a new place in the queue.
#[derive(Clone)]
struct DraggedQueued {
    id: u64,
    text: String,
}
impl Render for DraggedQueued {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = crate::theme::palette(cx);
        row()
            .opacity(0.9)
            .max_w(px(360.))
            .px_3()
            .py_1()
            .gap_2()
            .rounded(px(8.))
            .bg(rgb(colors.popover))
            .border_1()
            .border_color(rgb(colors.popover_border))
            .text_color(rgb(colors.text))
            .child(icon(IconName::Menu).size(px(13.)))
            .child(div().truncate().child(self.text.clone()))
    }
}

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

/// Flatten multi-line titles or answers into one space-separated line,
/// trimming per-line indentation so truncation keeps meaningful text.
fn collapse_lines(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for line in raw.split(['\n', '\r', '\u{2028}', '\u{2029}']) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        if trimmed.contains('\t') {
            out.push_str(&trimmed.replace('\t', " "));
        } else {
            out.push_str(trimmed);
        }
    }
    out
}

fn compact_title_for_root(raw: &str, root: Option<&Path>, max_chars: usize) -> String {
    let single = collapse_lines(raw);
    let shortened = if let Some(root) = root {
        let root_str = root.to_string_lossy();
        let root_no_slash = root_str.trim_start_matches('/');
        let with_slash = format!("{root_str}/");
        let no_slash = format!("{root_no_slash}/");
        if single.contains(&with_slash) {
            single.replace(&with_slash, "")
        } else if !root_no_slash.is_empty() && single.contains(&no_slash) {
            single.replace(&no_slash, "")
        } else {
            single
        }
    } else {
        single
    };
    middle_truncate(&shortened, max_chars)
}

/// Truncate long text in the middle so both the leading context and the
/// trailing filename or clause remain visible.
fn middle_truncate(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 6 {
        return text.to_string();
    }
    let keep = max_chars - 1;
    let head = (keep / 3).max(2);
    let tail = keep - head;
    let mut out = String::with_capacity(text.len());
    out.extend(&chars[..head]);
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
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
#[cfg(test)]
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

pub(super) fn format_submitted_message(
    title: &str,
    shown: &str,
    text: &str,
    images: &[ImageAttachment],
) -> (String, String, String) {
    if images.is_empty() {
        return (title.to_string(), shown.to_string(), text.to_string());
    }
    let next_title = if !title.trim().is_empty() {
        title.to_string()
    } else if images.len() == 1 {
        "Image 1".to_string()
    } else {
        format!("{} images", images.len())
    };
    let shown_images = images
        .iter()
        .enumerate()
        .map(|(i, image)| format!("![Image {}](<{}>)", i + 1, image.path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    let next_shown = if shown.trim().is_empty() {
        shown_images
    } else {
        format!("{shown}\n\n{shown_images}")
    };
    let agent_images = images
        .iter()
        .enumerate()
        .map(|(i, image)| format!("[Image {}]: @{}", i + 1, image.path.display()))
        .collect::<Vec<_>>()
        .join("\n");
    let next_text = if text.trim().is_empty() {
        agent_images
    } else {
        format!("{text}\n\n{agent_images}")
    };
    (next_title, next_shown, next_text)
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

fn model_family(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if lower.contains("orchestrator") {
        "Orchestrator"
    } else if lower.contains("gemini") {
        "Gemini"
    } else if lower.contains("claude") {
        "Claude"
    } else if lower.contains("gpt") || lower.contains("codex") || lower.starts_with('o') {
        "OpenAI"
    } else {
        "Models"
    }
}

/// A menu of everything a session setting can be, the current value checked.
/// Model lists are grouped by family when multiple families are present.
pub(super) fn choices(setting: &Setting, weak: WeakEntity<Workspace>, describe: bool) -> Vec<Entry> {
    if setting.role == Role::Model && setting.choices.len() > 4 {
        let families: Vec<&'static str> = setting
            .choices
            .iter()
            .map(|c| model_family(&c.name))
            .collect();
        let distinct = {
            let mut seen = Vec::new();
            for &f in &families {
                if !seen.contains(&f) {
                    seen.push(f);
                }
            }
            seen
        };
        if distinct.len() > 1 {
            let mut entries = Vec::new();
            for (group_idx, family) in distinct.into_iter().enumerate() {
                if group_idx > 0 {
                    entries.push(Entry::Separator);
                }
                entries.push(Entry::Label(family.into()));
                for (choice, &f) in setting.choices.iter().zip(&families) {
                    if f != family {
                        continue;
                    }
                    let (weak, id, value) = (weak.clone(), setting.id.clone(), choice.id.clone());
                    let mut item = Item::new(choice.name.clone())
                        .checked(choice.id == setting.current)
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.set_setting(id.clone(), value.clone(), cx));
                        });
                    if describe && let Some(detail) = &choice.detail {
                        item = item.description(detail.clone());
                    }
                    entries.push(Entry::Item(item));
                }
            }
            return entries;
        }
    }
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

/// Maximum width or height (in pixels) for stored chat image attachments.
const MAX_ATTACHMENT_IMAGE_DIM: u32 = 1280;

/// Minimum encoded byte size before non-JPEG images within dimension bounds are
/// checked for lossless/JPEG size optimization.
const OPTIMIZE_LARGE_IMAGE_BYTES: usize = 256 * 1024;

/// JPEG quality used when re-encoding opaque image attachments.
const ATTACHMENT_JPEG_QUALITY: u8 = 85;

/// Returns `true` when `img` has an alpha channel with any non-opaque pixel.
fn has_transparency(img: &image::DynamicImage) -> bool {
    if !img.color().has_alpha() {
        return false;
    }
    if let Some(rgba) = img.as_rgba8() {
        return rgba.pixels().any(|p| p.0[3] < 255);
    }
    img.to_rgba8().pixels().any(|p| p.0[3] < 255)
}

/// Encode `img` as PNG, or as quality-85 JPEG when opaque and smaller than PNG.
fn encode_optimal_image(img: &image::DynamicImage) -> Option<(Vec<u8>, &'static str)> {
    let mut png_out = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png_out, image::ImageFormat::Png).ok()?;
    let png_bytes = png_out.into_inner();
    if has_transparency(img) {
        return Some((png_bytes, "png"));
    }
    let owned_rgb;
    let rgb = match img.as_rgb8() {
        Some(rgb) => rgb,
        None => {
            owned_rgb = img.to_rgb8();
            &owned_rgb
        }
    };
    let mut jpg_out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg_out, ATTACHMENT_JPEG_QUALITY);
    if rgb.write_with_encoder(encoder).is_ok() && jpg_out.len() < png_bytes.len() {
        return Some((jpg_out, "jpg"));
    }
    Some((png_bytes, "png"))
}

/// Downscale an encoded image to fit within `max_dim`×`max_dim` (preserving aspect
/// ratio) and re-encode as JPEG (if opaque and smaller) or PNG. Returns `None` if
/// decoding/encoding fails or the image is already within bounds.
fn downscale_image_bytes(bytes: &[u8], max_dim: u32) -> Option<(Vec<u8>, &'static str)> {
    if max_dim == 0 {
        return None;
    }
    let img = image::load_from_memory(bytes).ok()?;
    if img.width() <= max_dim && img.height() <= max_dim {
        return None;
    }
    let resized = img.resize(max_dim, max_dim, image::imageops::FilterType::Triangle);
    encode_optimal_image(&resized)
}

fn store_attachment_image(bytes: &[u8], ext: &str) -> Option<PathBuf> {
    if let Some((resized, out_ext)) = downscale_image_bytes(bytes, MAX_ATTACHMENT_IMAGE_DIM) {
        return crate::agent::store_image(&resized, out_ext);
    }
    if bytes.len() > OPTIMIZE_LARGE_IMAGE_BYTES
        && !matches!(ext, "jpg" | "jpeg" | "gif" | "webp")
        && let Ok(img) = image::load_from_memory(bytes)
        && let Some((optimized, out_ext)) = encode_optimal_image(&img)
        && optimized.len() < bytes.len()
    {
        return crate::agent::store_image(&optimized, out_ext);
    }
    crate::agent::store_image(bytes, ext)
}

/// Semantic icon for each tool kind in the action timeline card.
fn tool_kind_icon(kind: Kind) -> Icon {
    match kind {
        Kind::Think => Glyph::Brain.into(),
        Kind::Read | Kind::Move => Glyph::FileText.into(),
        Kind::Search => IconName::Search.into(),
        Kind::Execute => Glyph::Terminal.into(),
        Kind::Edit => Glyph::Pencil.into(),
        Kind::Delete => IconName::Delete.into(),
        Kind::Fetch => IconName::Globe.into(),
        Kind::Other => Glyph::Plug.into(),
    }
}

/// Look up the turn's duration for an activity run: live active work duration
/// while running, or the enclosing `TurnEnded` duration once finished.
fn turn_duration_for_run(
    blocks: &[Block],
    end: usize,
    live: bool,
    live_worked_ms: Option<u64>,
) -> Option<u64> {
    if live {
        return live_worked_ms;
    }
    for block in blocks.get(end..).unwrap_or(&[]) {
        match block {
            Block::TurnEnded { worked_ms, .. } => return Some(*worked_ms),
            Block::User(_) => break,
            _ => {}
        }
    }
    None
}

/// Relative weights for proportional duration bars inside an action timeline card.
fn tool_step_weights(blocks: &[Block]) -> Vec<u64> {
    blocks
        .iter()
        .map(|block| match block {
            Block::Tool(tool) => {
                let output_weight = (tool.output.len() as u64 / 40).clamp(1, 20);
                let kind_weight = match tool.kind {
                    Kind::Execute => 4,
                    Kind::Search | Kind::Fetch => 3,
                    Kind::Edit => 3,
                    _ => 2,
                };
                output_weight + kind_weight
            }
            Block::Thought(text) => (text.len() as u64 / 80).clamp(1, 10),
            _ => 1,
        })
        .collect()
}

/// Calm header summary for an action timeline card: "3 actions · 12s" or "Working…".
fn action_card_summary(blocks: &[Block], live: bool, elapsed_ms: Option<u64>) -> String {
    if live {
        return match elapsed_ms {
            Some(ms) if ms >= 1000 => format!("Working · {}", duration(ms)),
            _ => "Working…".to_string(),
        };
    }
    let mut actions = 0usize;
    let mut thoughts = 0usize;
    let mut failed = 0usize;
    for block in blocks {
        match block {
            Block::Tool(tool) => {
                actions += 1;
                if tool.status == Status::Failed {
                    failed += 1;
                }
            }
            Block::Thought(_) => thoughts += 1,
            _ => {}
        }
    }
    let mut parts = Vec::new();
    if actions > 0 {
        parts.push(format!(
            "{actions} {}",
            if actions == 1 { "action" } else { "actions" }
        ));
    } else if thoughts > 0 {
        parts.push("Thought".to_string());
    } else {
        parts.push("Activity".to_string());
    }
    if failed > 0 {
        parts.push(format!("{failed} failed"));
    }
    if let Some(ms) = elapsed_ms
        && ms >= 1000
    {
        parts.push(duration(ms));
    }
    parts.join(" · ")
}

/// Shorten a model display name for the compact unified composer pill.
fn short_model_name(name: &str) -> String {
    let trimmed = name
        .trim()
        .strip_suffix(" (default)")
        .unwrap_or(name.trim());
    let compact = if trimmed.chars().count() > 20 {
        trimmed.strip_prefix("Claude ").unwrap_or(trimmed)
    } else {
        trimmed
    };
    middle_truncate(compact, 22)
}

impl Workspace {
    /// Store an image file in Chat's images folder when possible so it stays
    /// available to the agent and transcript, then append it to the composer strip.
    fn attach_image_path(&mut self, path: &Path, window: &mut Window, cx: &mut Context<Self>) {
        let label = path
            .file_name()
            .unwrap_or(path.as_os_str())
            .to_string_lossy()
            .into_owned();
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_else(|| "png".to_string());
        let stored = std::fs::metadata(path)
            .ok()
            .filter(|m| m.is_file() && m.len() <= 32 * 1024 * 1024)
            .and_then(|_| std::fs::read(path).ok())
            .and_then(|bytes| store_attachment_image(&bytes, &ext))
            .unwrap_or_else(|| path.to_path_buf());
        self.activate_pending_draft(window, cx);
        self.composer_images.push(ImageAttachment { path: stored, label });
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
    }

    /// Dropped or pasted files and folders: images go to the numbered tile strip
    /// above the prompt; other files go inline as chips at the caret.
    fn insert_dropped_paths(&mut self, paths: &[PathBuf], window: &mut Window, cx: &mut Context<Self>) {
        self.activate_pending_draft(window, cx);
        let mut other_paths = Vec::new();
        for path in paths {
            match media::kind(path) {
                Some(media::Kind::Image) => self.attach_image_path(path, window, cx),
                Some(media::Kind::Still) => {
                    if let Some(rendered) = media::still(path) {
                        let label = path
                            .file_name()
                            .unwrap_or(path.as_os_str())
                            .to_string_lossy()
                            .into_owned();
                        let stored = std::fs::read(&rendered)
                            .ok()
                            .and_then(|bytes| store_attachment_image(&bytes, "png"))
                            .unwrap_or(rendered);
                        self.composer_images.push(ImageAttachment { path: stored, label });
                        self.composer.update(cx, |input, cx| input.focus(window, cx));
                        cx.notify();
                    } else {
                        other_paths.push(path.clone());
                    }
                }
                _ => other_paths.push(path.clone()),
            }
        }
        if other_paths.is_empty() {
            return;
        }
        let root = self.current_project().path.as_deref();
        let text = dropped_paths(&other_paths, root, &mut self.file_mentions.borrow_mut(), window);
        if text.is_empty() {
            return;
        }
        self.composer.update(cx, |input, cx| {
            // No range means the active selection, or the caret when it is empty.
            input.replace_text_in_range(None, &text, window, cx);
            input.focus(window, cx);
        });
    }

    /// Files copied in Finder go into the message (images to the tile strip,
    /// other files as chips). An image on the clipboard goes into the tile strip,
    /// unless the text beside it is what was meant.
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
        let Some(path) = crate::pasteboard::image(cx).and_then(|(bytes, ext)| store_attachment_image(&bytes, ext)) else {
            return false;
        };
        self.activate_pending_draft(window, cx);
        self.composer_images.push(ImageAttachment {
            path,
            label: "Pasted image".into(),
        });
        self.composer.update(cx, |input, cx| input.focus(window, cx));
        cx.notify();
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

    /// ⌘ ⇧ L: add the selected lines of a file or diff, or else the transcript's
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
            .child(div().text_color(rgb(colors.quiet)).child("⌘ ⇧ L"))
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
        let (body_text, pictures) = output_images(&message.text);
        let bubble = col()
            .max_w(relative(0.82))
            .px_4()
            .py(px(10.))
            .gap(px(8.))
            .rounded(px(18.))
            .border_1()
            .border_color(rgb(colors.border))
            .bg(rgb(colors.selected))
            .when(!pictures.is_empty(), |s| {
                s.child(
                    row()
                        .gap(px(8.))
                        .flex_wrap()
                        .children(pictures.into_iter().enumerate().map(|(idx, path)| {
                            let badge = format!("Image {}", idx + 1);
                            let preview_label = SharedString::from(badge.clone());
                            let tip = format!("{badge} · Click to view");
                            let open_path = path.clone();
                            div()
                                .id(("user-msg-image", thread * 10_000 + block * 100 + idx))
                                .relative()
                                .size(px(56.))
                                .flex_shrink_0()
                                .rounded(px(10.))
                                .overflow_hidden()
                                .bg(rgb(colors.chrome))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .cursor_pointer()
                                .hover(|s| s.border_color(rgb(colors.text)))
                                .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                                .child(img(path).size_full().object_fit(ObjectFit::Cover))
                                .child(
                                    div()
                                        .absolute()
                                        .left(px(4.))
                                        .bottom(px(4.))
                                        .px(px(5.))
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(Hsla::from(rgb(colors.background)).opacity(0.86))
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.text))
                                        .child(badge),
                                )
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    s.preview_image = Some((open_path.clone(), preview_label.clone()));
                                    cx.notify();
                                }))
                        })),
                )
            })
            .when(!body_text.is_empty(), |s| {
                s.child(md::render(
                    SharedString::from(format!("user-{thread}-{block}")),
                    &body_text,
                    md::Breaks::Hard,
                    colors,
                    mono(),
                    px(crate::theme::mono_size()),
                    Some((self.selection.clone(), block)),
                    Some(on_link.clone()),
                ))
            });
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

    /// Thought progress stays one flush-left row tall, showing the latest
    /// update with middle truncation so long thoughts never indent or clip the end.
    fn thought_block(&self, colors: Palette, _thread: usize, _block: usize, text: &str, _cx: &mut Context<Self>) -> Div {
        let lines = thought_lines(text);
        let latest = lines.last().map(|s| s.as_ref()).unwrap_or("");
        let shown = middle_truncate(latest, 76);
        row()
            .h(px(24.))
            .px(px(8.))
            .gap(px(6.))
            .items_center()
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.quiet))
            .child(one_line(shown, 18.).flex_1().min_w_0())
            .when(lines.len() > 1, |s| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .text_color(Hsla::from(rgb(colors.quiet)).opacity(0.7))
                        .child(format!("{}", lines.len())),
                )
            })
    }

    /// Shorten an embedded project root path and middle-truncate long titles so
    /// the trailing filename or argument stays visible.
    fn compact_title(&self, raw: &str, max_chars: usize) -> String {
        compact_title_for_root(raw, self.current_project().path.as_deref(), max_chars)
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
                let (kind_icon, kind_tint) = super::file_kind::file_kind(&path);
                let file_mark = match tool.status {
                    Status::Running => spinner(colors).into_any_element(),
                    Status::Failed => icon(IconName::CircleX)
                        .size(px(12.))
                        .text_color(rgb(colors.red))
                        .into_any_element(),
                    _ => Icon::empty()
                        .path(kind_icon)
                        .size(px(13.))
                        .text_color(rgb(kind_tint.color(colors)))
                        .into_any_element(),
                };
                lines = lines.child(
                    row()
                        .id(("edit", index * 1000 + i))
                        .h(px(24.))
                        .px(px(8.))
                        .gap(px(6.))
                        .rounded(px(6.))
                        .text_size(px(crate::theme::scaled_ui(12.)))
                        .cursor_pointer()
                        .when(tool.status == Status::Running, |s| {
                            s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45))
                        })
                        .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.7)))
                        .child(div().text_color(rgb(colors.quiet)).child(match (tool.status, diff.old.is_some()) {
                            (Status::Pending, _) => "Wants to edit",
                            (Status::Failed, _) => "Didn't edit",
                            (_, false) => "Created",
                            _ => "Edited",
                        }))
                        .child(file_mark)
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
        let read_path = (tool.kind == Kind::Read).then(|| tool.locations.first()).flatten();
        let verb = if tool.kind == Kind::Execute {
            "Ran"
        } else if tool.kind == Kind::Read {
            "Analyzed"
        } else {
            verb
        };
        let group = SharedString::from(format!("tool-{thread}-{index}"));
        let line = row()
            .id(("tool", index))
            .group(group.clone())
            .h(px(24.))
            .px(px(8.))
            .gap(px(6.))
            .rounded(px(6.))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .when(tool.status == Status::Running, |s| {
                s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45))
            })
            .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.7)))
            .when(open, |s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.7)))
            .when(read_path.is_none(), |s| s.child(mark(glyph)))
            .when(!verb.is_empty(), |s| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .text_color(rgb(colors.quiet))
                        .child(verb),
                )
            })
            .when_some(read_path, |s, path| {
                let (kind_icon, kind_tint) = super::file_kind::file_kind(path);
                s.child(
                    Icon::empty()
                        .path(kind_icon)
                        .size(px(13.))
                        .text_color(rgb(kind_tint.color(colors))),
                )
            })
            .child(
                line_with_detail(
                    self.compact_title(&tool.title, 72),
                    (!detail.is_empty() && (open || tool.status == Status::Failed))
                        .then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                    18.,
                )
                .flex_1()
                .min_w_0()
                .text_color(rgb(if open { colors.text } else { colors.muted }))
                .when(!prose && read_path.is_none() && tool.kind != Kind::Execute, |s| {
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

    fn working_header(&self, colors: Palette, ready: bool, worked_ms: Option<u64>) -> Stateful<Div> {
        let label = if !ready {
            "Starting the agent…".to_string()
        } else if let Some(elapsed) = worked_ms {
            if elapsed >= 1000 {
                format!("Working for {}", duration(elapsed))
            } else {
                "Working…".to_string()
            }
        } else {
            "Working…".to_string()
        };
        row()
            .id("working-header")
            .h(px(26.))
            .gap(px(6.))
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.quiet))
            .child(spinner(colors))
            .child(label)
            .child(
                div()
                    .text_color(Hsla::from(rgb(colors.quiet)).opacity(0.7))
                    .child("esc to interrupt"),
            )
    }

    fn action_timeline_card(
        &self,
        window: &Window,
        colors: Palette,
        thread: &Thread,
        start: usize,
        end: usize,
        live: bool,
        collapsible: bool,
        expanded: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        let thread_id = thread.id;
        let slice = &thread.blocks[start..end];
        let elapsed_ms = turn_duration_for_run(&thread.blocks, end, live, thread.active_turn_worked_ms());
        let any_running = live
            || slice
                .iter()
                .any(|b| matches!(b, Block::Tool(t) if t.status == Status::Running));
        let any_failed = slice
            .iter()
            .any(|b| matches!(b, Block::Tool(t) if t.status == Status::Failed));
        let summary = action_card_summary(slice, live, elapsed_ms);
        let (done_steps, total_steps) = {
            let mut tools_total = 0usize;
            let mut tools_done = 0usize;
            let mut thoughts_total = 0usize;
            for block in slice {
                match block {
                    Block::Tool(tool) => {
                        tools_total += 1;
                        if tool.status != Status::Failed && tool.status != Status::Running {
                            tools_done += 1;
                        }
                    }
                    Block::Thought(_) => thoughts_total += 1,
                    _ => {}
                }
            }
            if tools_total > 0 {
                (tools_done, tools_total)
            } else {
                (thoughts_total, thoughts_total)
            }
        };
        let worked_label = match elapsed_ms {
            Some(ms) if ms >= 1000 => format!("Worked for {}", duration(ms)),
            _ => "Worked".to_string(),
        };
        let steps_label = if total_steps == 1 {
            format!("{done_steps}/1 step")
        } else {
            format!("{done_steps}/{total_steps} steps")
        };

        if !live && !expanded {
            let ring_color = if any_failed { colors.red } else { colors.muted };
            return div().my(px(2.)).child(
                row()
                    .id(SharedString::from(format!("summary-{thread_id}-{start}")))
                    .h(px(26.))
                    .gap(px(6.))
                    .items_center()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .text_color(rgb(colors.muted))
                    .when(collapsible, |s| {
                        s.cursor_pointer()
                            .hover(|s| s.text_color(rgb(colors.text)))
                            .active(|s| s.opacity(0.8))
                            .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                                let key = (thread_id, start);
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
                            }))
                    })
                    .child(worked_label)
                    .when(collapsible, |s| {
                        s.child(
                            icon(IconName::ChevronRight)
                                .size(px(11.))
                                .text_color(rgb(colors.quiet))
                                .flex_shrink_0(),
                        )
                    })
                    .when(total_steps > 0, |s| {
                        s.child(
                            row()
                                .gap(px(5.))
                                .items_center()
                                .child(
                                    div()
                                        .size(px(10.))
                                        .flex_shrink_0()
                                        .rounded_full()
                                        .border(px(1.5))
                                        .border_color(rgb(ring_color)),
                                )
                                .child(steps_label),
                        )
                    }),
            );
        }

        let status_indicator = if any_running {
            spinner(colors).into_any_element()
        } else {
            div()
                .size(px(10.))
                .flex_shrink_0()
                .rounded_full()
                .border(px(1.5))
                .border_color(rgb(if any_failed { colors.red } else { colors.muted }))
                .into_any_element()
        };

        let header_label = if !live && total_steps > 0 {
            format!("{worked_label} · {steps_label}")
        } else {
            summary
        };

        let header = row()
            .id(SharedString::from(format!("summary-{thread_id}-{start}")))
            .h(px(34.))
            .px(px(12.))
            .gap(px(8.))
            .items_center()
            .when(collapsible, |s| {
                s.cursor_pointer()
                    .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45)))
                    .active(|s| s.opacity(0.85))
                    .on_click(cx.listener(move |s, e: &ClickEvent, _, cx| {
                        let key = (thread_id, start);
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
                    }))
            })
            .child(status_indicator)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if expanded { colors.text } else { colors.muted }))
                    .child(header_label),
            )
            .when(live, |s| {
                s.child(
                    div()
                        .flex_shrink_0()
                        .text_size(px(crate::theme::scaled_ui(11.)))
                        .text_color(Hsla::from(rgb(colors.quiet)).opacity(0.75))
                        .child("esc to interrupt"),
                )
            })
            .when(collapsible, |s| {
                s.child(
                    icon(if expanded {
                        IconName::ChevronDown
                    } else {
                        IconName::ChevronRight
                    })
                    .size(px(12.))
                    .text_color(rgb(colors.quiet))
                    .flex_shrink_0(),
                )
            });

        let mut card = col()
            .my(px(4.))
            .rounded(px(10.))
            .bg(rgb(colors.panel))
            .border_1()
            .border_color(rgb(colors.border))
            .overflow_hidden()
            .child(header);

        if !expanded {
            return card;
        }

        let weights = tool_step_weights(slice);
        let total_weight: u64 = weights.iter().sum::<u64>().max(1);
        let max_weight: u64 = weights.iter().copied().max().unwrap_or(1).max(1);
        let count = slice.len();

        let mut steps = col()
            .border_t_1()
            .border_color(rgb(colors.row_border))
            .px(px(10.))
            .py(px(6.))
            .gap(px(2.));

        for (offset, block) in slice.iter().enumerate() {
            let index = start + offset;
            let weight = weights.get(offset).copied().unwrap_or(1);
            let share = (weight as f32 / max_weight as f32).clamp(0.15, 1.0);
            let step_ms = elapsed_ms.map(|total| (total * weight / total_weight).max(if total >= 1000 { 1000 } else { 0 }));
            let is_first = offset == 0;
            let is_last = offset + 1 == count;

            let step = match block {
                Block::Tool(tool) => self
                    .tool_timeline_step(
                        window,
                        colors,
                        thread_id,
                        index,
                        tool,
                        share,
                        step_ms,
                        is_first,
                        is_last,
                        cx,
                    )
                    .into_any_element(),
                Block::Thought(text) => {
                    let rail_gutter = col()
                        .w(px(18.))
                        .flex_shrink_0()
                        .items_center()
                        .relative()
                        .when(!is_first, |s| {
                            s.child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .h(px(6.))
                                    .w(px(1.))
                                    .bg(rgb(colors.row_border)),
                            )
                        })
                        .when(!is_last, |s| {
                            s.child(
                                div()
                                    .absolute()
                                    .bottom_0()
                                    .h(px(6.))
                                    .w(px(1.))
                                    .bg(rgb(colors.row_border)),
                            )
                        })
                        .child(
                            row()
                                .size(px(18.))
                                .justify_center()
                                .bg(rgb(colors.panel))
                                .child(
                                    icon(Glyph::Brain)
                                        .size(px(12.))
                                        .text_color(rgb(colors.quiet)),
                                ),
                        );
                    row()
                        .items_start()
                        .gap(px(6.))
                        .child(rail_gutter)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(self.thought_block(colors, thread_id, index, text, cx)),
                        )
                        .into_any_element()
                }
                _ => continue,
            };
            steps = steps.child(step);
        }

        let summary_key = (thread_id, start);
        let motion_id = self.summary_detail_motion.get(&summary_key).copied();
        let surface = if collapsible
            && motion_id.is_some_and(super::MotionAction::active)
            && !crate::motion::reduced()
        {
            crate::motion::Surface::Accordion
        } else {
            crate::motion::Surface::Instant
        };

        card = card.child(crate::motion::entrance(
            SharedString::from(format!(
                "timeline-body-{thread_id}-{start}-{}",
                motion_id.map_or(0, super::MotionAction::id)
            )),
            true,
            surface,
            steps,
        ));
        card
    }

    fn tool_timeline_step(
        &self,
        window: &Window,
        colors: Palette,
        thread: usize,
        index: usize,
        tool: &ToolCall,
        bar_share: f32,
        step_ms: Option<u64>,
        is_first: bool,
        is_last: bool,
        cx: &mut Context<Self>,
    ) -> Div {
        if !tool.diffs.is_empty() {
            return self.tool_block(window, colors, thread, index, tool, cx);
        }
        let (output, pictures) = output_images(&tool.output);
        let output = output.trim_end();
        let detail = match output
            .lines()
            .last()
            .map(str::trim)
            .filter(|l| !l.is_empty())
        {
            Some(last) => last.to_string(),
            None if pictures.len() == 1 => "1 image".to_string(),
            None if !pictures.is_empty() => format!("{} images", pictures.len()),
            None => String::new(),
        };
        let key = (thread, index);
        let open = self.open_tools.contains(&key);
        let prose = tool.kind == Kind::Think;
        let read_path = (tool.kind == Kind::Read)
            .then(|| tool.locations.first())
            .flatten();

        let step_icon = match tool.status {
            Status::Running => spinner(colors).into_any_element(),
            Status::Failed => icon(IconName::CircleX)
                .size(px(12.))
                .text_color(rgb(colors.red))
                .into_any_element(),
            _ if read_path.is_some() => {
                let path = read_path.expect("checked");
                let (kind_icon, kind_tint) = super::file_kind::file_kind(path);
                Icon::empty()
                    .path(kind_icon)
                    .size(px(13.))
                    .text_color(rgb(kind_tint.color(colors)))
                    .into_any_element()
            }
            _ => icon(tool_kind_icon(tool.kind))
                .size(px(12.))
                .text_color(rgb(if tool.kind == Kind::Edit {
                    colors.amber
                } else {
                    colors.muted
                }))
                .into_any_element(),
        };

        let bar_color = match tool.status {
            Status::Failed => colors.red,
            Status::Running => colors.blue,
            _ => colors.quiet,
        };
        let duration_label = step_ms.map(|ms| {
            if ms >= 1000 {
                duration(ms)
            } else {
                "<1s".to_string()
            }
        });

        let group = SharedString::from(format!("tool-{thread}-{index}"));
        let row_line = row()
            .id(("tool", index))
            .group(group.clone())
            .h(px(26.))
            .px(px(4.))
            .gap(px(6.))
            .rounded(px(6.))
            .items_center()
            .text_size(px(crate::theme::scaled_ui(12.)))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .when(tool.status == Status::Running, |s| {
                s.bg(Hsla::from(rgb(colors.hover)).opacity(0.45))
            })
            .hover(|s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.65)))
            .when(open, |s| s.bg(Hsla::from(rgb(colors.hover)).opacity(0.65)))
            .child(
                col()
                    .w(px(18.))
                    .h_full()
                    .flex_shrink_0()
                    .items_center()
                    .justify_center()
                    .relative()
                    .when(!is_first, |s| {
                        s.child(
                            div()
                                .absolute()
                                .top_0()
                                .h(px(6.))
                                .w(px(1.))
                                .bg(rgb(colors.row_border)),
                        )
                    })
                    .when(!is_last || open, |s| {
                        s.child(
                            div()
                                .absolute()
                                .bottom_0()
                                .h(px(6.))
                                .w(px(1.))
                                .bg(rgb(colors.row_border)),
                        )
                    })
                    .child(
                        row()
                            .size(px(16.))
                            .justify_center()
                            .bg(rgb(colors.panel))
                            .child(step_icon),
                    ),
            )
            .child(
                line_with_detail(
                    self.compact_title(&tool.title, 64),
                    (!detail.is_empty() && (open || tool.status == Status::Failed))
                        .then(|| (SharedString::from(detail), Hsla::from(rgb(colors.quiet)))),
                    18.,
                )
                .flex_1()
                .min_w_0()
                .text_color(rgb(if open { colors.text } else { colors.muted })),
            )
            .child(
                div()
                    .w(px(38.))
                    .h(px(4.))
                    .flex_shrink_0()
                    .rounded_full()
                    .bg(rgb(colors.hover))
                    .overflow_hidden()
                    .child(
                        div()
                            .h_full()
                            .w(px((38. * bar_share).max(5.)))
                            .rounded_full()
                            .bg(Hsla::from(rgb(bar_color)).opacity(0.5)),
                    ),
            )
            .when_some(duration_label, |s, label| {
                s.child(
                    div()
                        .w(px(34.))
                        .flex_shrink_0()
                        .text_right()
                        .font_family(mono())
                        .text_size(px(crate::theme::scaled_mono(10.5)))
                        .text_color(rgb(colors.quiet))
                        .child(label),
                )
            })
            .child(
                div()
                    .flex_shrink_0()
                    .when(!open, |s| s.opacity(0.35).group_hover(group, |s| s.opacity(1.)))
                    .child(
                        icon(if open {
                            IconName::ChevronDown
                        } else {
                            IconName::ChevronRight
                        })
                        .size(px(11.))
                        .text_color(rgb(colors.quiet)),
                    ),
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
            return div().child(row_line);
        }

        let mut lines = output
            .lines()
            .map(super::syntax::expand_tabs)
            .collect::<Vec<_>>();
        let hidden = lines.len().saturating_sub(TOOL_OUTPUT_LINES);
        lines.drain(..hidden);
        let motion_id = self.tool_detail_motion.get(&key).copied();
        let surface = if motion_id.is_some_and(super::MotionAction::active)
            && !crate::motion::reduced()
        {
            crate::motion::Surface::Accordion
        } else {
            crate::motion::Surface::Instant
        };

        col().child(row_line).child(crate::motion::entrance(
            SharedString::from(format!(
                "tool-detail-{thread}-{index}-{}",
                motion_id.map_or(0, super::MotionAction::id)
            )),
            true,
            surface,
            col()
                .mt_1()
                .mb_1()
                .ml(px(24.))
                .rounded(px(8.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.background))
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
                            .max_h(px(240.))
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
        ))
    }

    /// The agent asking before it acts: pending requests stand out as a single
    /// focused card, while answered permissions collapse into quiet status rows
    /// so a sequence of allow/deny steps stays easy to scan.
    fn permission_block(&self, colors: Palette, permission: &Permission, cx: &mut Context<Self>) -> Div {
        let id = permission.id;
        let full_title = permission.title.trim();
        let tip_text = (full_title.chars().count() > 76 || full_title.contains(['\n', '\r']))
            .then(|| middle_truncate(full_title, 600));
        let title = self.compact_title(&permission.title, 76);
        if let Some(chosen) = &permission.chosen {
            let allowed = permission.allowed();
            let (tint_bg, tint_fg) = match allowed {
                Some(true) => (colors.green_tint, colors.green),
                Some(false) => (colors.red_tint, colors.red),
                None => (colors.panel, colors.muted),
            };
            let settled = row()
                .id(SharedString::from(format!("permission-settled-{id}")))
                .h(px(24.))
                .px(px(8.))
                .gap(px(6.))
                .overflow_hidden()
                .items_center()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .when_some(tip_text, |s, tip| {
                    s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                })
                .child(
                    icon(Glyph::ShieldCheck)
                        .size(px(12.))
                        .text_color(rgb(tint_fg)),
                )
                .child(
                    one_line(title, 18.)
                        .flex_1()
                        .min_w_0()
                        .text_color(rgb(colors.quiet)),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .px(px(7.))
                        .py(px(1.))
                        .rounded_full()
                        .bg(rgb(tint_bg))
                        .text_size(px(crate::theme::scaled_ui(10.5)))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(tint_fg))
                        .child(chosen.clone()),
                );
            return div().child(settled);
        }
        let mut actions = row().flex_shrink_0().gap_2();
        let has_allow = permission.answers.iter().any(|a| a.allow);
        let mut shown_allow_tip = false;
        let mut shown_deny_tip = false;
        for (i, Answer { id: answer, name, allow }) in permission.answers.iter().enumerate() {
            let (answer, name, allow) = (answer.clone(), name.clone(), *allow);
            let tip = if allow && !shown_allow_tip {
                shown_allow_tip = true;
                Some("Allow · ↵ or Y")
            } else if !allow && !shown_deny_tip {
                shown_deny_tip = true;
                Some("Deny · N or Esc")
            } else {
                None
            };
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
                    .when_some(tip, |s, tip| {
                        s.tooltip(move |w, cx| Tooltip::new(tip).build(w, cx))
                    })
                    .child(name.clone())
                    .on_click(cx.listener(move |s, _, _, cx| s.answer(id, Some((answer.clone(), name.clone())), cx))),
            );
        }
        if has_allow {
            actions = actions.child(
                row()
                    .id(SharedString::from(format!("allow-all-{id}")))
                    .debug_selector(move || format!("allow-all-{id}"))
                    .h(px(26.))
                    .px(px(10.))
                    .rounded(px(8.))
                    .border_1()
                    .border_color(rgb(colors.border))
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .tooltip(|w, cx| Tooltip::new("Auto-approve all permissions in this thread · A").build(w, cx))
                    .child("Allow all")
                    .on_click(cx.listener(|s, _, _, cx| s.allow_all_for_thread(cx))),
            );
        }
        card(colors)
            .my_1()
            .border_color(rgb(colors.blue))
            .bg(Hsla::from(rgb(colors.blue_tint)).opacity(0.25))
            .child(
                row()
                    .min_h(px(40.))
                    .pl_3()
                    .pr_2()
                    .py(px(6.))
                    .gap_2()
                    .child(icon(Glyph::ShieldCheck).flex_shrink_0().text_color(rgb(colors.blue)))
                    .child(
                        div()
                            .id(SharedString::from(format!("permission-pending-title-{id}")))
                            .flex_1()
                            .min_w_0()
                            .when_some(tip_text, |s, tip| {
                                s.tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                            })
                            .child(one_line(title, 18.)),
                    )
                    .child(actions),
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
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.side = Side::Changes;
                            s.set_side_open(true, true, cx);
                        })),
                ),
        )
    }

    /// Open a native file picker to attach files or folders to the active draft.
    fn pick_attachments(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let receiver = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Attach to message".into()),
        });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = receiver.await else {
                return;
            };
            let _ = this.update_in(cx, |s, window, cx| {
                s.insert_dropped_paths(&paths, window, cx);
            });
        })
        .detach();
    }

    fn composer_context_shelf(
        &self,
        colors: Palette,
        thread: &Thread,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let project = self.current_project();
        let project_name = project.path.as_ref().map(|_| project.name.clone());
        let branch = project
            .path
            .as_ref()
            .and_then(|root| self.git_snapshots.get(root))
            .and_then(|res| res.as_ref().ok())
            .map(|snap| snap.branch.clone());
        let started = !thread.blocks.is_empty() && !thread.unloaded;
        let usage_pct = thread
            .usage
            .filter(|(_, size)| *size > 0)
            .map(|(used, size)| ((used as f64 / size as f64) * 100.0).round().clamp(0.0, 100.0) as u64);
        if branch.is_none() && project_name.is_none() && usage_pct.is_none() && !started {
            return None;
        }

        let usage_color = match usage_pct {
            Some(pct) if pct >= 92 => colors.red,
            Some(pct) if pct >= 80 => colors.amber,
            _ => colors.muted,
        };

        let fresh_switch = thread.switch.as_ref().filter(|s| s.fresh_thread);
        let writing_note =
            fresh_switch.is_some_and(|s| matches!(s.note, crate::model::NoteStage::Writing(_)));
        let tip = match (thread.usage.filter(|(_, size)| *size > 0), usage_pct) {
            (Some((used, size)), Some(pct)) => format!(
                "Context · {} / {} ({pct}%) — Hand off to a fresh thread",
                super::dashboard::fmt_tokens(used),
                super::dashboard::fmt_tokens(size)
            ),
            _ => "Hand off to a fresh thread".to_string(),
        };
        let trigger = row()
            .id("context-handoff-button")
            .debug_selector(|| "context-handoff-button".into())
            .h(px(22.))
            .px(px(7.))
            .mx(px(-5.))
            .gap(px(5.))
            .items_center()
            .rounded(px(6.))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
            .active(|s| s.pt(px(1.)).opacity(0.85))
            .when_some(usage_pct, |s, pct| {
                s.child(
                    row()
                        .gap(px(4.))
                        .items_center()
                        .text_color(rgb(usage_color))
                        .child(icon(Glyph::Gauge).size(px(12.)))
                        .child(div().font_family(mono()).child(format!("{pct}%"))),
                )
                .child(div().text_color(rgb(colors.quiet)).child("·"))
            })
            .map(|s| {
                if writing_note {
                    s.child(
                        row()
                            .gap(px(5.))
                            .items_center()
                            .text_color(rgb(colors.blue))
                            .child(spinner(colors))
                            .child("Writing note…"),
                    )
                } else if fresh_switch.is_some() {
                    s.child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .text_color(rgb(colors.blue))
                            .child(icon(IconName::ArrowRight).size(px(11.)))
                            .child("Handing off…"),
                    )
                } else {
                    s.child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .when(!started, |s| s.text_color(rgb(colors.quiet)))
                            .when(usage_pct.is_none(), |s| {
                                s.child(icon(IconName::ArrowRight).size(px(11.)))
                            })
                            .child("Hand off"),
                    )
                }
            })
            .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx));

        let right_slot = Some(
            self.popover_trigger(
                "context-handoff",
                trigger,
                Corner::BottomRight,
                290.,
                None,
                |s, weak, _| {
                    let thread = s.current_thread();
                    let empty = thread.is_none_or(|t| t.blocks.is_empty());
                    let loaded = thread.is_some_and(|t| !t.unloaded && !t.blocks.is_empty());
                    let busy = thread.is_some_and(|t| t.is_active());
                    let signed_out = thread.is_some_and(|t| {
                        s.agent_auth(t.agent) == crate::agent::AuthStatus::SignedOut
                    });
                    let pending_fresh = thread
                        .and_then(|t| t.switch.as_ref())
                        .filter(|p| p.fresh_thread)
                        .map(|p| {
                            (
                                p.note != crate::model::NoteStage::None,
                                matches!(p.note, crate::model::NoteStage::Writing(_)),
                            )
                        });
                    let any_switch = thread.is_some_and(|t| t.switch.is_some());
                    let usage_detail = thread
                        .and_then(|t| t.usage)
                        .filter(|(_, size)| *size > 0)
                        .map(|(used, size)| {
                            format!(
                                "{} / {}",
                                super::dashboard::fmt_tokens(used),
                                super::dashboard::fmt_tokens(size)
                            )
                        });

                    let mut entries = vec![Entry::Section(
                        icon(IconName::ArrowRight),
                        if busy {
                            "Hand off after this turn".into()
                        } else {
                            "Hand off to fresh thread".into()
                        },
                    )];

                    let waiting_instant = pending_fresh.is_some_and(|(note, _)| !note);
                    let mut instant_item = Item::new("Hand off")
                        .icon(IconName::ArrowRight)
                        .description("Start a fresh thread with a compact digest")
                        .checked(waiting_instant)
                        .disabled(!loaded)
                        .on_click({
                            let weak = weak.clone();
                            move |window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.request_fresh_handoff(false, window, cx);
                                });
                            }
                        });
                    if empty {
                        instant_item = instant_item.detail("No messages yet");
                    } else if waiting_instant {
                        instant_item = instant_item.detail("After this turn");
                    }
                    entries.push(Entry::Item(instant_item));

                    let waiting_note = pending_fresh.filter(|(note, _)| *note);
                    let mut note_item = Item::new("Hand off with a note")
                        .icon(icon(Glyph::Pencil))
                        .description("Have the current agent write a handoff note first")
                        .checked(waiting_note.is_some())
                        .disabled(!loaded || signed_out)
                        .on_click({
                            let weak = weak.clone();
                            move |window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    s.request_fresh_handoff(true, window, cx);
                                });
                            }
                        });
                    if empty {
                        note_item = note_item.detail("No messages yet");
                    } else if signed_out {
                        note_item = note_item.detail("Not signed in");
                    } else if let Some((_, writing)) = waiting_note {
                        note_item = note_item.detail(if writing {
                            "Writing note"
                        } else {
                            "After this turn"
                        });
                    }
                    entries.push(Entry::Item(note_item));

                    if any_switch {
                        let weak = weak.clone();
                        let label = if pending_fresh.is_some() {
                            "Cancel handoff"
                        } else {
                            "Cancel switch"
                        };
                        entries.push(Entry::Separator);
                        entries.push(Entry::Item(Item::new(label).on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.cancel_agent_switch(cx));
                        })));
                    }

                    entries.push(Entry::Separator);
                    let mut inspect = Item::new("Inspect context")
                        .icon(icon(Glyph::Gauge))
                        .on_click(move |_, cx| {
                            let _ = weak.update(cx, |s, cx| s.show_side(Side::Budget, cx));
                        });
                    if let Some(detail) = usage_detail {
                        inspect = inspect.detail(detail);
                    }
                    entries.push(Entry::Item(inspect));
                    entries
                },
                cx,
            ),
        );

        Some(
            row()
                .w_full()
                .max_w(px(COLUMN))
                .mx_auto()
                .px(px(14.))
                .child(
                    row()
                        .w_full()
                        .h(px(28.))
                        .px(px(12.))
                        .gap(px(10.))
                        .items_center()
                        .rounded_t(px(11.))
                        .bg(rgb(colors.chrome))
                        .border_t_1()
                        .border_l_1()
                        .border_r_1()
                        .border_color(rgb(colors.row_border))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.muted))
                        .when_some(branch, |s, branch| {
                            s.child(
                                row()
                                    .gap(px(5.))
                                    .items_center()
                                    .min_w_0()
                                    .child(icon(Glyph::Branch).size(px(12.)).text_color(rgb(colors.quiet)))
                                    .child(div().font_family(mono()).truncate().max_w(px(180.)).child(branch)),
                            )
                        })
                        .when_some(project_name, |s, name| {
                            s.child(
                                row()
                                    .gap(px(5.))
                                    .items_center()
                                    .min_w_0()
                                    .child(icon(IconName::Folder).size(px(12.)).text_color(rgb(colors.quiet)))
                                    .child(div().truncate().max_w(px(200.)).child(name)),
                            )
                        })
                        .child(div().flex_1())
                        .when_some(right_slot, |s, slot| s.child(slot)),
                ),
        )
    }

    /// Messages waiting for the turn to end, in a tray on top of the composer.
    /// Each can be steered in now, edited in place, deleted, or moved, by drag
    /// or from its menu.
    fn queue_tray(&self, colors: Palette, thread: &Thread, top: bool, cx: &mut Context<Self>) -> Option<Div> {
        if thread.queued.is_empty() {
            return None;
        }
        let count = thread.queued.len();
        let can_steer = thread.can_steer_now();
        let can_interrupt = thread.can_interrupt_now();
        let editing = self.queue_edit.as_ref().filter(|(t, ..)| *t == thread.id);
        let small = px(crate::theme::scaled_ui(12.));
        let button = |id: SharedString| {
            let selector = id.to_string();
            row()
                .id(id)
                .debug_selector(move || selector.clone())
                .h(px(24.))
                .px(px(6.))
                .gap(px(5.))
                .flex_shrink_0()
                .rounded(px(6.))
                .text_size(small)
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
        };
        let rows = thread.queued.iter().enumerate().map(|(i, message)| {
            let id = message.id;
            let editor = editing.filter(|(_, e, _)| *e == id).map(|(_, _, editor)| editor.clone());
            let base = row()
                .id(ElementId::from(SharedString::from(format!("queued-{id}"))))
                .w_full()
                .min_h(px(40.))
                .px(px(12.))
                .gap(px(10.))
                .when(i > 0, |s| s.border_t_1().border_color(rgb(colors.row_border)));
            if let Some(editor) = editor {
                return base
                    .py(px(6.))
                    .items_start()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .on_mouse_down_out(cx.listener(|s, _, window, cx| {
                        s.close_queued_edit(false, false, window, cx);
                    }))
                    .child(
                        div()
                            .key_context("QueueEdit")
                            .flex_1()
                            .min_w_0()
                            .pt(px(4.))
                            .text_size(px(crate::theme::scaled_ui(13.)))
                            .child(Input::new(&editor).appearance(false).p_0()),
                    )
                    .child(
                        button(format!("queued-cancel-{id}").into())
                            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                            .child("Cancel")
                            .tooltip(|w, cx| Tooltip::new("Keep it as it was · esc").build(w, cx))
                            .on_click(cx.listener(|s, _, window, cx| s.finish_queued_edit(false, window, cx))),
                    )
                    .child(
                        button(format!("queued-save-{id}").into())
                            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                            .text_color(rgb(colors.text))
                            .child("Save")
                            .tooltip(|w, cx| Tooltip::new("Save · ↵\nNew line · ⇧↵").build(w, cx))
                            .on_click(cx.listener(|s, _, window, cx| s.finish_queued_edit(true, window, cx))),
                    );
            }
            let text = message.shown.to_string();
            let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or_default().trim().to_string();
            let dragged = DraggedQueued { id, text: first_line.clone() };
            base.items_center()
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedQueued>(move |s, _, _, _| s.bg(rgb(colors.hover)))
                .on_drop(cx.listener(move |s, dragged: &DraggedQueued, _, cx| s.drop_queued(dragged.id, id, cx)))
                .child(
                    div()
                        .id(ElementId::from(SharedString::from(format!("queued-grip-{id}"))))
                        .flex_shrink_0()
                        .cursor_grab()
                        .text_color(rgb(colors.quiet))
                        .child(icon(IconName::Menu).size(px(13.)))
                        .tooltip(|w, cx| Tooltip::new("Drag to reorder").build(w, cx)),
                )
                .child(
                    div()
                        .id(ElementId::from(SharedString::from(format!("queued-text-{id}"))))
                        .debug_selector(move || format!("queued-text-{id}"))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(px(crate::theme::scaled_ui(13.)))
                        .text_color(rgb(colors.text))
                        .cursor_text()
                        .child(first_line)
                        .tooltip(move |w, cx| Tooltip::new(text.clone()).build(w, cx))
                        .on_click(cx.listener(move |s, _, window, cx| s.edit_queued(id, window, cx))),
                )
                .when(can_steer, |s| {
                    s.child(
                        button(format!("queued-steer-{id}").into())
                            .child(icon(IconName::Redo).size(px(12.)))
                            .child("Steer")
                            .tooltip(|w, cx| Tooltip::new("Send into the running turn now").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| s.steer_queued(id, cx))),
                    )
                })
                .when(!can_steer && can_interrupt, |s| {
                    s.child(
                        button(format!("queued-interrupt-{id}").into())
                            .child(icon(IconName::Redo).size(px(12.)))
                            .child("Interrupt & send")
                            .tooltip(|w, cx| Tooltip::new("Cancel the running turn and send now").build(w, cx))
                            .on_click(cx.listener(move |s, _, _, cx| s.interrupt_queued(id, cx))),
                    )
                })
                .child(
                    button(format!("queued-delete-{id}").into())
                        .child(icon(IconName::Delete).size(px(13.)))
                        .tooltip(|w, cx| Tooltip::new("Delete").build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| s.remove_queued(id, cx))),
                )
                .child(
                    button(format!("queued-more-{id}").into())
                        .child(icon(IconName::Ellipsis).size(px(13.)))
                        .on_click(cx.listener(move |s, e: &ClickEvent, window, cx| {
                            s.queued_menu(id, i, count, e.position(), window, cx)
                        })),
                )
        });
        Some(
            row().w_full().max_w(px(COLUMN)).mx_auto().px(px(14.)).child(
                col()
                    .id("queue-tray")
                    .debug_selector(|| "queue-tray".into())
                    .w_full()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .when(top, |s| s.rounded_t(px(12.)).border_t_1())
                    .border_l_1()
                    .border_r_1()
                    .border_color(rgb(colors.row_border))
                    .bg(rgb(colors.chrome))
                    .children(rows),
            ),
        )
    }

    /// The menu behind a queued message's ⋯ button.
    fn queued_menu(
        &mut self,
        id: u64,
        index: usize,
        count: usize,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let weak = cx.weak_entity();
        let build: crate::menu::Builder = Rc::new(move |cx: &App| {
            let (can_steer, can_interrupt) = weak
                .upgrade()
                .and_then(|w| {
                    let t = w.read(cx).current_thread()?;
                    Some((t.can_steer_now(), t.can_interrupt_now()))
                })
                .unwrap_or((false, false));
            let item = |label: &'static str, enabled: bool, act: fn(&mut Workspace, u64, &mut Window, &mut Context<Workspace>)| {
                let weak = weak.clone();
                Entry::Item(Item::new(label).disabled(!enabled).on_click(move |window, cx| {
                    let _ = weak.update(cx, |s, cx| act(s, id, window, cx));
                }))
            };
            let mut entries = vec![
                item("Edit", true, |s, id, window, cx| s.edit_queued(id, window, cx)),
            ];
            if can_steer {
                entries.push(item("Steer now", true, |s, id, _, cx| s.steer_queued(id, cx)));
            } else if can_interrupt {
                entries.push(item("Interrupt and send now", true, |s, id, _, cx| s.interrupt_queued(id, cx)));
            }
            entries.extend([
                Entry::Separator,
                item("Send next", index > 0, |s, id, _, cx| s.shift_queued(id, None, cx)),
                item("Move up", index > 0, |s, id, _, cx| s.shift_queued(id, Some(-1), cx)),
                item("Move down", index + 1 < count, |s, id, _, cx| s.shift_queued(id, Some(1), cx)),
                Entry::Separator,
                item("Delete", true, |s, id, _, cx| s.remove_queued(id, cx)),
            ]);
            entries
        });
        self.open_popover(true, "queued-menu", position, Corner::BottomRight, 210., None, build, window, cx);
    }

    fn has_pending_handoff(&self) -> bool {
        self.pending_handoff_seed
            .as_ref()
            .zip(self.current_thread())
            .is_some_and(|((target_id, digest), thread)| {
                thread.id == *target_id && !digest.trim().is_empty()
            })
    }

    fn composer_handoff_strip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        let (target_id, digest) = self.pending_handoff_seed.as_ref()?;
        if !self.current_thread().is_some_and(|t| t.id == *target_id) || digest.trim().is_empty() {
            return None;
        }
        let is_note = digest.contains("\n## Note from ");
        let preview = digest
            .lines()
            .filter(|line| !line.trim().is_empty())
            .take(4)
            .collect::<Vec<_>>()
            .join("\n");
        let heading = if is_note {
            "Previous thread handoff note"
        } else {
            "Previous thread summary"
        };
        let tip = if preview.is_empty() {
            format!("{heading} will be sent with your next message")
        } else {
            format!("{heading} attached:\n{preview}")
        };
        Some(
            row()
                .px(px(14.))
                .pt(px(12.))
                .child(
                    row()
                        .id("composer-handoff-badge")
                        .debug_selector(|| "composer-handoff-badge".into())
                        .px(px(10.))
                        .py(px(5.))
                        .gap(px(6.))
                        .items_center()
                        .rounded(px(8.))
                        .bg(rgb(colors.chrome))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .text_size(px(crate::theme::scaled_ui(11.5)))
                        .text_color(rgb(colors.muted))
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .child(if is_note {
                            icon(Glyph::Pencil).size(px(11.))
                        } else {
                            icon(IconName::ArrowRight).size(px(11.))
                        })
                        .child(if is_note {
                            "Handoff note attached"
                        } else {
                            "Handoff context attached"
                        })
                        .child(
                            row()
                                .id("remove-composer-handoff")
                                .debug_selector(|| "remove-composer-handoff".into())
                                .ml(px(2.))
                                .size(px(16.))
                                .justify_center()
                                .rounded_full()
                                .text_color(rgb(colors.muted))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.panel)).text_color(rgb(colors.text)))
                                .child(icon(IconName::Close).size(px(10.)))
                                .on_click(cx.listener(|s, _, _, cx| {
                                    cx.stop_propagation();
                                    s.pending_handoff_seed = None;
                                    cx.notify();
                                })),
                        ),
                ),
        )
    }

    fn composer_image_strip(&self, colors: Palette, cx: &mut Context<Self>) -> Option<Div> {
        if self.composer_images.is_empty() {
            return None;
        }
        Some(
            row()
                .px(px(14.))
                .pt(px(12.))
                .gap(px(8.))
                .flex_wrap()
                .children(self.composer_images.iter().enumerate().map(|(idx, item)| {
                    let badge = format!("Image {}", idx + 1);
                    let preview_label = SharedString::from(format!("{badge} · {}", item.label));
                    let tip = format!("{badge} · {} · Click to view", item.label);
                    let open_path = item.path.clone();
                    div()
                        .id(("composer-image", idx))
                        .debug_selector(move || format!("composer-image-{idx}"))
                        .relative()
                        .size(px(56.))
                        .flex_shrink_0()
                        .rounded(px(10.))
                        .overflow_hidden()
                        .bg(rgb(colors.chrome))
                        .border_1()
                        .border_color(rgb(colors.border))
                        .cursor_pointer()
                        .hover(|s| s.border_color(rgb(colors.text)).shadow_sm())
                        .tooltip(move |w, cx| Tooltip::new(tip.clone()).build(w, cx))
                        .on_click(cx.listener(move |s, _, _, cx| {
                            s.preview_image = Some((open_path.clone(), preview_label.clone()));
                            cx.notify();
                        }))
                        .child(img(item.path.clone()).size_full().object_fit(ObjectFit::Cover))
                        .child(
                            div()
                                .absolute()
                                .left(px(4.))
                                .bottom(px(4.))
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(4.))
                                .bg(Hsla::from(rgb(colors.background)).opacity(0.86))
                                .text_size(px(10.))
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(rgb(colors.text))
                                .child(badge),
                        )
                        .child(
                            row()
                                .id(("remove-composer-image", idx))
                                .absolute()
                                .top(px(3.))
                                .right(px(3.))
                                .size(px(18.))
                                .justify_center()
                                .rounded_full()
                                .bg(Hsla::from(rgb(colors.background)).opacity(0.86))
                                .border_1()
                                .border_color(rgb(colors.border))
                                .text_color(rgb(colors.muted))
                                .cursor_pointer()
                                .hover(|s| s.bg(rgb(colors.panel)).text_color(rgb(colors.text)))
                                .child(icon(IconName::Close).size(px(10.)))
                                .on_click(cx.listener(move |s, _, _, cx| {
                                    cx.stop_propagation();
                                    if idx < s.composer_images.len() {
                                        s.composer_images.remove(idx);
                                        cx.notify();
                                    }
                                })),
                        )
                })),
        )
    }

    pub(super) fn image_lightbox_view(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (path, _label_text) = self.preview_image.as_ref()?;
        let img_path = path.clone();

        Some(
            div()
                .id("image-lightbox-backdrop")
                .debug_selector(|| "image-lightbox".into())
                .occlude()
                .absolute()
                .inset_0()
                .bg(Hsla::from(rgb(0x000000)).opacity(0.72))
                .flex()
                .items_center()
                .justify_center()
                .p(px(32.))
                .on_click(cx.listener(|s, _, _, cx| {
                    s.preview_image = None;
                    cx.notify();
                }))
                .child(
                    div()
                        .id("image-lightbox-card")
                        .max_w(relative(0.86))
                        .max_h(relative(0.84))
                        .flex()
                        .items_center()
                        .justify_center()
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.stop_propagation();
                        }))
                        .child(
                            img(img_path)
                                .max_w_full()
                                .max_h_full()
                                .rounded(px(10.))
                                .shadow_xl()
                                .object_fit(ObjectFit::ScaleDown),
                        ),
                )
                .into_any_element(),
        )
    }

    fn composer_view(&self, colors: Palette, thread: &Thread, window: &Window, cx: &mut Context<Self>) -> Div {
        let empty = self.composer.read(cx).value().trim().is_empty() && self.composer_images.is_empty();
        let busy = thread.state.busy();
        let focused = self.composer.read(cx).focus_handle(cx).is_focused(window);
        // The composer sits low in the window, so its menus open upward.
        let agent_name = self.agent_name(thread);
        let agent_label = match &thread.switch {
            Some(switch) if switch.fresh_thread => format!("{agent_name} → Fresh thread"),
            Some(switch) => format!("{agent_name} → {}", switch.to),
            None => agent_name.to_string(),
        };
        let has_model = thread.settings.iter().any(|s| s.role == Role::Model);
        let agent = self.popover_trigger(
            "agent",
            row()
                .id("agent-button")
                .h(px(24.))
                .px(px(7.))
                .gap(px(5.))
                .rounded_full()
                .text_size(px(crate::theme::scaled_ui(11.5)))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                .active(|s| s.pt(px(1.)).opacity(0.85))
                .child(icon(self.agent_glyph(thread.agent)).size(px(13.)))
                .when(!has_model || thread.switch.is_some(), |s| {
                    s.child(div().max_w(px(120.)).truncate().child(agent_label.clone()))
                })
                .tooltip(move |w, cx| {
                    Tooltip::new(format!("Agent · {agent_label}")).build(w, cx)
                }),
            Corner::BottomRight,
            260.,
            None,
            |s, weak, _| {
                let thread = s.current_thread();
                let started = thread.is_some_and(|t| !t.blocks.is_empty());
                let current = thread.map(|t| t.agent);
                let loaded = thread.is_some_and(|t| !t.unloaded);
                let busy = thread.is_some_and(|t| !t.can_hand_off());
                let pending_agent = thread
                    .and_then(|t| t.switch.as_ref())
                    .filter(|p| !p.fresh_thread)
                    .map(|p| {
                        (
                            p.agent,
                            p.note != crate::model::NoteStage::None,
                            matches!(p.note, crate::model::NoteStage::Writing(_)),
                        )
                    });
                let pending_fresh = thread
                    .and_then(|t| t.switch.as_ref())
                    .filter(|p| p.fresh_thread)
                    .map(|p| {
                        (
                            p.note != crate::model::NoteStage::None,
                            matches!(p.note, crate::model::NoteStage::Writing(_)),
                        )
                    });
                let mut entries = vec![match (started, busy) {
                    (false, _) => Entry::Section(icon(Glyph::Message), "Agent".into()),
                    (true, false) => Entry::Section(icon(IconName::ArrowRight), "Hand off to".into()),
                    (true, true) => Entry::Section(icon(IconName::ArrowRight), "Switch after this turn".into()),
                }];
                let agent_items = |entries: &mut Vec<Entry>, note: bool| {
                    for (i, spec) in s.settings.agents.iter().enumerate() {
                        let weak = weak.clone();
                        let signed_out = s.agent_auth(i) == crate::agent::AuthStatus::SignedOut;
                        let is_current = current == Some(i);
                        if started && is_current {
                            let waiting = pending_fresh.filter(|(n, _)| *n == note);
                            let mut item = Item::new(spec.name.clone())
                                .icon(super::chrome::agent_glyph(Some(spec)))
                                .checked(waiting.is_some())
                                .disabled(!loaded || (note && signed_out))
                                .on_click(move |window, cx| {
                                    let _ = weak.update(cx, |s, cx| {
                                        s.request_fresh_handoff(note, window, cx);
                                    });
                                });
                            if note && signed_out {
                                item = item.detail("Not signed in");
                            } else if let Some((_, writing)) = waiting {
                                item = item.detail(if writing { "Writing note" } else { "After this turn" });
                            } else {
                                item = item.detail("Fresh thread");
                            }
                            entries.push(Entry::Item(item));
                            continue;
                        }
                        let waiting = pending_agent.filter(|(a, n, _)| *a == i && *n == note);
                        let mut item = Item::new(spec.name.clone())
                            .icon(super::chrome::agent_glyph(Some(spec)))
                            .checked(if started { waiting.is_some() } else { is_current })
                            .disabled(signed_out || (started && !loaded))
                            .on_click(move |window, cx| {
                                let _ = weak.update(cx, |s, cx| {
                                    if note {
                                        s.request_agent_switch_with(i, true, cx)
                                    } else {
                                        s.request_agent_switch(i, window, cx)
                                    }
                                });
                            });
                        if signed_out {
                            item = item.detail("Not signed in");
                        } else if let Some((_, _, writing)) = waiting {
                            item = item.detail(if writing { "Writing note" } else { "After this turn" });
                        }
                        entries.push(Entry::Item(item));
                    }
                };
                agent_items(&mut entries, false);
                if started {
                    entries.push(Entry::Separator);
                    entries.push(Entry::Section(icon(Glyph::Pencil), "Hand off with a note".into()));
                    agent_items(&mut entries, true);
                }
                if pending_agent.is_some() || pending_fresh.is_some() {
                    let weak = weak.clone();
                    let label = if pending_fresh.is_some() {
                        "Cancel handoff"
                    } else {
                        "Cancel switch"
                    };
                    entries.push(Entry::Separator);
                    entries.push(Entry::Item(Item::new(label).on_click(move |_, cx| {
                        let _ = weak.update(cx, |s, cx| s.cancel_agent_switch(cx));
                    })));
                }
                entries
            },
            cx,
        );
        let mode = thread.settings.iter().find(|s| s.role == Role::Mode).map(|setting| {
            self.popover_trigger(
                "mode",
                option(
                    colors,
                    "mode-button",
                    Glyph::ShieldCheck,
                    setting.current_name().to_string(),
                    "How much the agent may do before asking",
                ),
                Corner::BottomLeft,
                300.,
                None,
                move |s, weak, _| {
                    s.setting(Role::Mode)
                        .map(|setting| choices(setting, weak, true))
                        .unwrap_or_default()
                },
                cx,
            )
        });
        let model = thread.settings.iter().find(|s| s.role == Role::Model).map(|setting| {
            let full_name = setting.current_name().to_string();
            let short = short_model_name(&full_name);
            self.popover_trigger(
                "model",
                row()
                    .id("model-button")
                    .h(px(24.))
                    .max_w(px(168.))
                    .px(px(7.))
                    .rounded_full()
                    .text_size(px(crate::theme::scaled_ui(11.5)))
                    .text_color(rgb(colors.text))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)))
                    .active(|s| s.pt(px(1.)).opacity(0.85))
                    .child(div().truncate().child(short))
                    .tooltip(move |w, cx| {
                        Tooltip::new(format!("Model · {full_name}")).build(w, cx)
                    }),
                Corner::BottomRight,
                300.,
                (setting.choices.len() > 5).then_some("Filter models…"),
                move |s, weak, _| {
                    s.setting(Role::Model)
                        .map(|setting| choices(setting, weak, false))
                        .unwrap_or_default()
                },
                cx,
            )
        });
        // Effort is a scale, so it gets a tactile track popover rather than a list.
        let effort = thread.settings.iter().find(|s| s.role == Role::Effort).map(|setting| {
            self.anchor(
                "effort",
                row()
                    .id("effort-button")
                    .h(px(22.))
                    .px(px(7.))
                    .gap(px(4.))
                    .rounded_full()
                    .bg(rgb(if self.effort_open { colors.hover } else { colors.panel }))
                    .border_1()
                    .border_color(rgb(colors.row_border))
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(if self.effort_open { colors.text } else { colors.muted }))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                    .active(|s| s.pt(px(1.)).opacity(0.85))
                    .child(icon(Glyph::Gauge).size(px(11.)))
                    .child(div().truncate().child(setting.current_name().to_string()))
                    .tooltip(|w, cx| Tooltip::new("Reasoning effort").build(w, cx))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|s, _, window, cx| {
                            window.prevent_default();
                            if s.effort_open {
                                s.dismissed = Some(("effort", Instant::now()));
                                s.close_effort(cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
                    .on_click(cx.listener(|s, e: &ClickEvent, _, cx| {
                        s.toggle_effort(!e.is_keyboard(), cx);
                    })),
            )
        });
        let attach = row()
            .id("attach-files")
            .size(px(28.))
            .flex_shrink_0()
            .justify_center()
            .rounded_full()
            .bg(rgb(colors.hover))
            .text_color(rgb(colors.muted))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(colors.selected)).text_color(rgb(colors.text)))
            .active(|s| s.pt(px(1.)).opacity(0.85))
            .child(icon(IconName::Plus).size(px(13.)))
            .tooltip(|w, cx| Tooltip::new("Attach files or folders").build(w, cx))
            .on_click(cx.listener(|s, _, window, cx| s.pick_attachments(window, cx)));
        let stop = busy.then(|| {
            row()
                .id("stop")
                .size(px(28.))
                .ml_1()
                .flex_shrink_0()
                .justify_center()
                .rounded_full()
                .bg(rgb(colors.hover))
                .border_1()
                .border_color(rgb(colors.border))
                .text_color(rgb(colors.muted))
                .cursor_pointer()
                .hover(|s| {
                    s.bg(rgb(colors.red_tint))
                        .border_color(rgb(colors.red))
                        .text_color(rgb(colors.red))
                })
                .active(|s| s.pt(px(1.)).opacity(0.85))
                .child(icon(Glyph::Stop).size(px(11.)))
                .tooltip(|w, cx| Tooltip::new("Stop · esc").build(w, cx))
                .on_click(cx.listener(|s, _, _, cx| s.stop(cx)))
        });
        // An interrupted thread with nothing typed offers to carry on instead.
        let resume = empty && thread.interrupted();
        let interrupt_mode = thread.ready && !thread.supports_steering;
        let primary_send = row()
            .id("send")
            .debug_selector(|| "send".into())
            .flex_shrink_0()
            .justify_center()
            .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
            .when(busy, |s| s.h(px(28.)).px(px(11.)).gap(px(5.)).text_size(px(crate::theme::scaled_ui(12.))))
            .when(!busy, |s| s.size(px(28.)).rounded_full())
            .map(|s| {
                if busy {
                    if empty {
                        s.text_color(rgb(colors.quiet))
                    } else {
                        s.text_color(rgb(colors.primary_text))
                            .cursor_pointer()
                            .hover(|s| s.bg(Hsla::from(rgb(colors.primary_text)).opacity(0.12)))
                            .active(|s| s.pt(px(1.)).bg(Hsla::from(rgb(colors.primary_text)).opacity(0.2)))
                    }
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
                    "Send · ↵ or ⌘↵"
                } else if interrupt_mode {
                    "Queue after this turn · ↵\nInterrupt and send now · ⌘↵"
                } else {
                    "Queue after this turn · ↵\nSteer now · ⌘↵"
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
                    .h(px(28.))
                    .w(px(24.))
                    .flex_shrink_0()
                    .justify_center()
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .border_l_1()
                    .border_color(
                        Hsla::from(rgb(if empty {
                            colors.border
                        } else {
                            colors.primary_text
                        }))
                        .opacity(0.28),
                    )
                    .text_color(rgb(if empty {
                        colors.quiet
                    } else {
                        colors.primary_text
                    }))
                    .map(|s| {
                        if empty {
                            s
                        } else {
                            s.cursor_pointer()
                                .hover(|s| s.bg(Hsla::from(rgb(colors.primary_text)).opacity(0.12)))
                                .active(|s| s.pt(px(1.)).bg(Hsla::from(rgb(colors.primary_text)).opacity(0.2)))
                        }
                    })
                    .child(icon(IconName::ChevronDown).size(px(11.))),
                Corner::BottomRight,
                250.,
                None,
                move |s, weak, cx| {
                    let draft_empty = s.composer.read(cx).value().trim().is_empty() && s.composer_images.is_empty();
                    let active_thread = s.current_thread().filter(|t| t.id == thread_id);
                    let is_busy = active_thread.is_some_and(|t| t.state.busy());
                    let interrupt = active_thread.is_some_and(Thread::can_interrupt_now);
                    let immediate_label = if interrupt {
                        "Interrupt and send now"
                    } else {
                        "Steer now"
                    };
                    let immediate_detail = if draft_empty {
                        "Write a message first"
                    } else if !is_busy {
                        "Available while working"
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
                            Item::new(immediate_label)
                                .detail(immediate_detail)
                                .disabled(draft_empty || !is_busy)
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
                .when(empty, |s| s.border_1().border_color(rgb(colors.border)))
                .bg(rgb(if empty { colors.hover } else { colors.blue }))
                .child(primary_send)
                .child(menu)
                .into_any_element()
        } else {
            primary_send.ml_1().into_any_element()
        };
        let has_effort = effort.is_some();
        let mut model_group = row()
            .h(px(28.))
            .px(px(3.))
            .gap(px(2.))
            .items_center()
            .rounded_full()
            .bg(rgb(colors.chrome))
            .border_1()
            .border_color(rgb(colors.row_border))
            .child(agent);
        if let Some(model_el) = model {
            model_group = model_group
                .child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("·"))
                .child(model_el);
        }
        if let Some(effort_el) = effort {
            if has_effort && !has_model {
                model_group = model_group.child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("·"));
            } else if has_effort {
                model_group = model_group.child(div().text_size(px(crate::theme::scaled_ui(11.))).text_color(rgb(colors.quiet)).child("·"));
            }
            model_group = model_group.child(effort_el);
        }
        // Soft floating card centered beneath the transcript.
        let composer_anchors = self.anchors.clone();
        let composer = col()
            .debug_selector(|| "composer-card".into())
            .relative()
            .w_full()
            .max_w(px(COLUMN))
            .mx_auto()
            .min_h(px(90.))
            .rounded(px(16.))
            .border_1()
            .border_color(if focused {
                Hsla::from(rgb(colors.text)).opacity(0.22)
            } else {
                rgb(colors.border).into()
            })
            .bg(rgb(colors.panel))
            .shadow_md()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|s, _, window, cx| {
                    window.prevent_default();
                    if s.popup.is_none() && !s.composer.read(cx).focus_handle(cx).is_focused(window) {
                        s.composer.update(cx, |input, cx| input.focus(window, cx));
                    }
                }),
            )
            .group_drag_over::<ExternalPaths>(CHAT_DROP, move |s| {
                s.bg(rgb(colors.blue_tint)).border_color(rgb(colors.blue))
            })
            // Ahead of the input's own paste, which only knows text.
            .capture_action(cx.listener(|s, _: &gpui_component::input::Paste, window, cx| {
                if s.paste_image(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .children(self.composer_handoff_strip(colors, cx))
            .children(self.composer_image_strip(colors, cx))
            .child(
                div()
                    .key_context("Composer")
                    .capture_action(cx.listener(|s, _: &gpui_component::input::MoveUp, window, cx| {
                        if s.handle_composer_move_up(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|s, _: &gpui_component::input::MoveDown, window, cx| {
                        if s.handle_composer_move_down(window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .capture_action(cx.listener(|s, _: &gpui_component::input::IndentInline, window, cx| {
                        if s.try_apply_composer_command(points::Command::Indent, window, cx) {
                            cx.stop_propagation();
                        }
                    }))
                    .flex_1()
                    .cursor_text()
                    .px(px(16.))
                    .pt(px(if self.composer_images.is_empty() && !self.has_pending_handoff() {
                        14.
                    } else {
                        8.
                    }))
                    .pb(px(6.))
                    .child(
                    // No padding of its own, so its text starts at its top-left and chips land true.
                    div().relative().child(Input::new(&self.composer).appearance(false).p_0()).child(self.chip_overlay(colors)),
                ),
            )
            .child(
                row()
                    .h(px(42.))
                    .px(px(12.))
                    .pb(px(8.))
                    .gap(px(10.))
                    .items_center()
                    // Cluster 1: Attach + Mode
                    .child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .child(attach)
                            .children(mode)
                            .when(thread.allow_all_permissions, |s| {
                                s.child(
                                    row()
                                        .id("composer-allow-all")
                                        .debug_selector(|| "composer-allow-all".into())
                                        .h(px(24.))
                                        .px(px(8.))
                                        .gap(px(4.))
                                        .rounded_full()
                                        .bg(rgb(colors.green_tint))
                                        .border_1()
                                        .border_color(Hsla::from(rgb(colors.green)).opacity(0.45))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(rgb(colors.green))
                                        .cursor_pointer()
                                        .hover(|s| s.opacity(0.85))
                                        .tooltip(|w, cx| {
                                            Tooltip::new("Auto-approving all permissions in this thread · Click to turn off")
                                                .build(w, cx)
                                        })
                                        .child(icon(Glyph::ShieldCheck).size(px(11.)))
                                        .child("Allow all")
                                        .child(icon(IconName::Close).size(px(10.)))
                                        .on_click(cx.listener(|s, _, _, cx| {
                                            s.disable_allow_all_for_thread(cx);
                                        })),
                                )
                            })
                            .when(thread.session.is_some() && !thread.ready, |s| {
                                s.child(
                                    row()
                                        .px(px(6.))
                                        .gap(px(5.))
                                        .text_size(px(crate::theme::scaled_ui(11.5)))
                                        .text_color(rgb(colors.quiet))
                                        .child(spinner(colors))
                                        .child("Connecting…"),
                                )
                            }),
                    )
                    // Cluster 2: Unified Agent · Model · Effort pill
                    .child(model_group)
                    .child(div().flex_1())
                    // Cluster 3: Stop + Queue / Steer split button
                    .child(
                        row()
                            .gap(px(4.))
                            .items_center()
                            .children(stop)
                            .child(send),
                    ),
            )
            .child(
                canvas(
                    move |bounds, _, _| {
                        composer_anchors.borrow_mut().insert("composer-box", bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            );
        let composer = self.with_command_menu(composer, colors, window, cx);
        let composer = self.with_mention_menu(composer, colors, window, cx);
        let shelf = self.composer_context_shelf(colors, thread, cx);
        let queue = self.queue_tray(colors, thread, shelf.is_none(), cx);
        let shell = col()
            .w_full()
            .children(shelf)
            .children(queue)
            .child(composer);
        div().w_full().px_5().pb_4().pt_2().child(shell)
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
            TranscriptRow::Activity { start, end, live } => self
                .action_timeline_card(window, colors, thread, start, end, live, false, true, cx)
                .into_any_element(),
            TranscriptRow::Summary {
                start,
                end,
                expanded,
            } => self
                .action_timeline_card(window, colors, thread, start, end, false, true, expanded, cx)
                .into_any_element(),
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
                    Block::Handoff { from, to, delta, note, brief, .. } => {
                        // Only the latest handoff, with nothing said since, can be taken back.
                        let undoable = thread.undoable_hand_off().is_some()
                            && !thread.blocks[index + 1..].iter().any(|b| matches!(b, Block::Handoff { .. }));
                        let mut label = if *delta {
                            format!("Handed back from {from} to {to} · {to} resumes its session")
                        } else {
                            format!("Handed off from {from} to {to}")
                        };
                        if *note {
                            label.push_str(" · with a note");
                        }
                        let key = (thread.id, index);
                        let open = self.open_handoffs.contains(&key);
                        let divider = row()
                            .py(px(6.))
                            .gap_2()
                            .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)))
                            .child(
                                row()
                                    .id(ElementId::from(SharedString::from(format!("handoff-{}-{index}", thread.id))))
                                    .gap_1()
                                    .px(px(5.))
                                    .rounded(px(6.))
                                    .cursor_pointer()
                                    .hover(|s| s.bg(rgb(colors.hover)))
                                    .child(meta(colors, label))
                                    .child(meta(colors, if open { "Hide what was sent".into() } else { "Show what was sent".into() }))
                                    .on_click(cx.listener(move |s, _, _, cx| {
                                        if !s.open_handoffs.remove(&key) {
                                            s.open_handoffs.insert(key);
                                        }
                                        cx.notify();
                                    })),
                            )
                            .when(undoable, |row| {
                                row.child(
                                    div()
                                        .id(ElementId::from(SharedString::from(format!("undo-handoff-{}-{index}", thread.id))))
                                        .px(px(5.))
                                        .rounded(px(6.))
                                        .text_size(px(crate::theme::scaled_ui(11.)))
                                        .text_color(rgb(colors.muted))
                                        .cursor_pointer()
                                        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                                        .child("Undo")
                                        .on_click(cx.listener(|s, _, _, cx| s.undo_agent_switch(cx))),
                                )
                            })
                            .child(div().flex_1().h(px(1.)).bg(rgb(colors.border)));
                        if open {
                            col()
                                .child(divider)
                                .child(
                                    div()
                                        .mb_2()
                                        .p_2()
                                        .rounded(px(8.))
                                        .border_1()
                                        .border_color(rgb(colors.border))
                                        .text_size(px(crate::theme::scaled_ui(11.5)))
                                        .text_color(rgb(colors.muted))
                                        .line_height(relative(1.5))
                                        .child(brief.clone()),
                                )
                                .into_any_element()
                        } else {
                            divider.into_any_element()
                        }
                    }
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
            TranscriptRow::Working => self.working_header(colors, thread.ready, thread.active_turn_worked_ms()).into_any_element(),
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

    /// Collapsible live task checklist card above the composer when the active thread has a plan.
    fn chat_plan_card(&self, colors: Palette, thread: &Thread, cx: &mut Context<Self>) -> Option<Div> {
        use crate::agent::Step;
        if thread.plan.is_empty() {
            return None;
        }
        let total = thread.plan.len();
        let done = thread.plan.iter().filter(|(s, _)| *s == Step::Done).count();
        let active_step = thread
            .plan
            .iter()
            .find(|(s, _)| *s == Step::Doing)
            .map(|(_, text)| text.as_str());
        let all_done = done == total;
        let open = self.chat_plan_open;

        let header_status: AnyElement = if active_step.is_some() {
            working_dots(("chat-plan-header", thread.id), colors.blue)
        } else if all_done {
            icon(IconName::CircleCheck)
                .size(px(14.))
                .text_color(rgb(colors.green))
                .into_any_element()
        } else {
            div()
                .size(px(13.))
                .rounded_full()
                .border_1()
                .border_color(Hsla::from(rgb(colors.muted)).opacity(0.7))
                .into_any_element()
        };

        let header_title = if !open {
            active_step
                .map(str::to_string)
                .unwrap_or_else(|| if all_done { "All tasks done".into() } else { "Tasks".into() })
        } else if all_done {
            "Tasks · All done".into()
        } else {
            "Tasks".into()
        };

        let header = row()
            .id("chat-plan-toggle")
            .debug_selector(|| "chat-plan-toggle".into())
            .gap(px(8.))
            .items_center()
            .cursor_pointer()
            .on_click(cx.listener(|s, _, _, cx| {
                s.chat_plan_open = !s.chat_plan_open;
                cx.notify();
            }))
            .child(
                div()
                    .w(px(16.))
                    .flex_shrink_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(header_status),
            )
            .child(
                one_line(header_title, 18.)
                    .flex_1()
                    .min_w_0()
                    .text_size(px(crate::theme::scaled_ui(12.5)))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if !open && active_step.is_some() {
                        colors.text
                    } else {
                        colors.muted
                    })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(px(crate::theme::scaled_ui(11.)))
                    .text_color(rgb(colors.quiet))
                    .child(format!("{done}/{total}")),
            )
            .child(
                icon(if open {
                    IconName::ChevronDown
                } else {
                    IconName::ChevronRight
                })
                .size(px(13.))
                .text_color(rgb(colors.quiet)),
            );

        let mut card = col()
            .w_full()
            .px(px(14.))
            .py(px(10.))
            .rounded(px(12.))
            .bg(Hsla::from(rgb(colors.panel)).opacity(0.65))
            .border_1()
            .border_color(Hsla::from(rgb(colors.border)).opacity(0.65))
            .child(header);

        if open {
            let mut list = col().pt(px(8.)).gap(px(8.));
            for (idx, (step, text)) in thread.plan.iter().enumerate() {
                let mark: AnyElement = match step {
                    Step::Done => icon(IconName::CircleCheck)
                        .size(px(14.))
                        .text_color(rgb(colors.muted))
                        .into_any_element(),
                    Step::Doing => working_dots(
                        ("chat-plan-step", thread.id.saturating_mul(64).saturating_add(idx)),
                        colors.blue,
                    ),
                    Step::Todo => div()
                        .size(px(13.))
                        .rounded_full()
                        .border_1()
                        .border_color(Hsla::from(rgb(colors.muted)).opacity(0.7))
                        .into_any_element(),
                };
                let label = div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(crate::theme::scaled_ui(13.)))
                    .line_height(px(18.))
                    .text_color(match step {
                        Step::Done => Hsla::from(rgb(colors.muted)),
                        Step::Doing => Hsla::from(rgb(colors.text)),
                        Step::Todo => Hsla::from(rgb(colors.text)).opacity(0.85),
                    })
                    .when(*step == Step::Doing, |d| d.font_weight(FontWeight::MEDIUM))
                    .child(text.clone());

                list = list.child(
                    row()
                        .gap(px(10.))
                        .items_center()
                        .child(
                            div()
                                .w(px(16.))
                                .flex_shrink_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(mark),
                        )
                        .child(label),
                );
            }
            card = card.child(list);
        }

        Some(
            div()
                .flex_shrink_0()
                .w_full()
                .px_5()
                .pb(px(6.))
                .child(div().w_full().max_w(px(COLUMN)).mx_auto().child(card)),
        )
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
                .on_scroll_wheel(cx.listener(|s, e: &ScrollWheelEvent, _, cx| {
                    s.smooth_scroll_generation = s.smooth_scroll_generation.wrapping_add(1);
                    let prev_follow = s.follow;
                    let dy = e.delta.pixel_delta(px(16.)).y;
                    if dy > px(0.) {
                        s.follow = false;
                    } else if dy < px(0.) {
                        let end = -s.transcript.max_offset().height;
                        s.follow = s.transcript.offset().y + dy <= end + px(2.);
                    }
                    if s.follow != prev_follow {
                        cx.notify();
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
                                    .on_click(cx.listener(move |s, _, window, cx| {
                                        s.follow = false;
                                        let top = s.selection.borrow().block_top(block_idx);
                                        if let Some(y) = top {
                                            let view = s.transcript.bounds();
                                            let offset = s.transcript.offset();
                                            let max = s.transcript.max_offset().height;
                                            let to = (offset.y - (y - (view.top() + px(16.))))
                                                .clamp(-max, px(0.));
                                            s.scroll_transcript_smoothly(to, window, cx);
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
        let show_scroll_to_latest = !(thread.blocks.is_empty() && thread.problem.is_none())
            && !self.follow
            && self.transcript.max_offset().height > px(24.)
            && self.transcript.offset().y > -self.transcript.max_offset().height + px(24.);
        let scroll_to_latest = show_scroll_to_latest.then(|| {
            div()
                .absolute()
                .bottom(px(14.))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .child(
                    div()
                        .id("scroll-to-latest")
                        .debug_selector(|| "scroll-to-latest".into())
                        .occlude()
                        .size(px(34.))
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded_full()
                        .bg(Hsla::from(rgb(colors.popover)).opacity(0.92))
                        .border_1()
                        .border_color(Hsla::from(rgb(colors.border)).opacity(0.85))
                        .shadow_md()
                        .text_color(rgb(colors.muted))
                        .cursor_pointer()
                        .hover(|s| {
                            s.bg(rgb(colors.popover_hover))
                                .border_color(rgb(colors.border))
                                .text_color(rgb(colors.text))
                        })
                        .active(|s| s.opacity(0.85))
                        .tooltip(|w, cx| Tooltip::new("Scroll to latest").build(w, cx))
                        .child(icon(IconName::ArrowDown).size(px(15.)))
                        .on_click(cx.listener(|s, _, _, cx| {
                            s.smooth_scroll_generation = s.smooth_scroll_generation.wrapping_add(1);
                            s.follow = true;
                            s.transcript.scroll_to_bottom();
                            cx.notify();
                        })),
                )
        });
        col()
            .id(CHAT_DROP)
            .group(CHAT_DROP)
            .relative()
            .size_full()
            .debug_selector(|| CHAT_DROP.into())
            .on_drop(cx.listener(|s, paths: &ExternalPaths, window, cx| {
                s.insert_dropped_paths(paths.paths(), window, cx);
            }))
            .child(div().relative().flex_1().min_h_0().child(transcript).children(prompt_rail).children(scroll_to_latest).children(find_bar).when_some(selection_ends, |s, (start, end)| {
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
            .when_some(self.chat_plan_card(colors, thread, cx), |c, card| c.child(card))
            .child(div().flex_shrink_0().w_full().child(self.composer_view(colors, thread, window, cx)))
            .when(self.shooting_stars_on(), |c| {
                c.child(super::stars::ShootingStarsField::new(colors))
            })
            .when(self.snow_on(), |c| {
                c.child(super::snow::SnowField::new(
                    colors,
                    self.anchors.clone(),
                    self.snow_typing_pulse,
                    self.snow_typing_u,
                ))
            })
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
    fn middle_truncate_preserves_trailing_end_and_unicode() {
        assert_eq!(super::middle_truncate("short.rs", 20), "short.rs");
        let long = "File Users/TT/Documents/personal/ideas/events-management/src/lib/programme-schedule.ts";
        let truncated = super::middle_truncate(long, 36);
        assert!(truncated.contains('…'));
        assert!(truncated.ends_with("programme-schedule.ts"));
        assert_eq!(truncated.chars().count(), 36);
    }

    #[test]
    fn compact_title_flattens_multiline_commands_and_strips_project_root() {
        let multiline = "node -e '\nconst fs = require(\"fs\");\n  for (const x of y) {\n    console.log(s.slice(Math.max(0, idx - 60), idx + 320));\n    break;\n  }\n}'";
        let compact = super::compact_title_for_root(
            multiline,
            Some(std::path::Path::new("/Users/TT/project")),
            76,
        );
        assert!(!compact.contains('\n') && !compact.contains('\r'));
        assert!(compact.starts_with("node -e ' const fs ="));
        assert!(compact.ends_with("break; } }'"));
        assert!(compact.chars().count() <= 76);

        let with_root = "rg -n Allow /Users/TT/project/src/workspace/chat.rs";
        assert_eq!(
            super::compact_title_for_root(
                with_root,
                Some(std::path::Path::new("/Users/TT/project")),
                76,
            ),
            "rg -n Allow src/workspace/chat.rs"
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

    #[test]
    fn formats_multiple_images_with_cardinality_labels() {
        use super::{super::ImageAttachment, format_submitted_message};
        use std::path::PathBuf;
        let images = vec![
            ImageAttachment {
                path: PathBuf::from("/tmp/images/one.png"),
                label: "Screenshot 1.png".into(),
            },
            ImageAttachment {
                path: PathBuf::from("/tmp/images/two.png"),
                label: "Screenshot 2.png".into(),
            },
        ];
        let (title, shown, text) = format_submitted_message(
            "Compare Image 1 and Image 2",
            "Compare Image 1 and Image 2",
            "Compare Image 1 and Image 2",
            &images,
        );
        assert_eq!(title, "Compare Image 1 and Image 2");
        assert!(shown.contains("![Image 1](</tmp/images/one.png>)"));
        assert!(shown.contains("![Image 2](</tmp/images/two.png>)"));
        assert!(text.contains("[Image 1]: @/tmp/images/one.png"));
        assert!(text.contains("[Image 2]: @/tmp/images/two.png"));

        let (empty_title, _, _) = format_submitted_message("", "", "", &images);
        assert_eq!(empty_title, "2 images");
    }

    #[test]
    fn downscales_oversized_png_attachments_only() {
        let encode_png = |w: u32, h: u32| -> Vec<u8> {
            let img = image::DynamicImage::new_rgba8(w, h);
            let mut buf = std::io::Cursor::new(Vec::new());
            img.write_to(&mut buf, image::ImageFormat::Png).unwrap();
            buf.into_inner()
        };

        let large = encode_png(2560, 1440);
        let (resized, ext) = super::downscale_image_bytes(&large, 1280).expect("2560x1440 should downscale");
        assert_eq!(ext, "png");
        let decoded = image::load_from_memory(&resized).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1280, 720));

        let portrait = encode_png(1440, 2560);
        let (resized_portrait, ext_portrait) =
            super::downscale_image_bytes(&portrait, 1280).expect("1440x2560 should downscale");
        assert_eq!(ext_portrait, "png");
        let decoded_portrait = image::load_from_memory(&resized_portrait).unwrap();
        assert_eq!((decoded_portrait.width(), decoded_portrait.height()), (720, 1280));

        let small = encode_png(640, 480);
        assert_eq!(super::downscale_image_bytes(&small, 1280), None);
        assert_eq!(super::downscale_image_bytes(&encode_png(1280, 1280), 1280), None);
        assert_eq!(super::downscale_image_bytes(b"not an image", 1280), None);
    }

    #[test]
    fn downscales_opaque_image_to_smaller_jpeg_and_preserves_transparent_png() {
        let noisy_rgba = |w: u32, h: u32, alpha: u8| -> Vec<u8> {
            let mut img = image::RgbaImage::new(w, h);
            for (x, y, pixel) in img.enumerate_pixels_mut() {
                let r = ((x.wrapping_mul(37) ^ y.wrapping_mul(17)) & 0xff) as u8;
                let g = ((x.wrapping_mul(53).wrapping_add(y.wrapping_mul(29))) & 0xff) as u8;
                let b = ((x ^ y).wrapping_mul(97) & 0xff) as u8;
                *pixel = image::Rgba([r, g, b, alpha]);
            }
            let mut buf = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut buf, image::ImageFormat::Png)
                .unwrap();
            buf.into_inner()
        };

        // Opaque RGBA image (all alpha == 255) should encode as a smaller JPEG.
        let opaque_png = noisy_rgba(1600, 1200, 255);
        let (optimized, ext) = super::downscale_image_bytes(&opaque_png, 1280).expect("opaque image should downscale");
        assert_eq!(ext, "jpg");
        assert!(optimized.len() < opaque_png.len());
        let decoded = image::load_from_memory(&optimized).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1280, 960));

        // Semi-transparent RGBA image must preserve PNG.
        let transparent_png = noisy_rgba(1600, 1200, 128);
        let (kept_png, ext) =
            super::downscale_image_bytes(&transparent_png, 1280).expect("transparent image should downscale");
        assert_eq!(ext, "png");
        let decoded = image::load_from_memory(&kept_png).unwrap();
        assert_eq!((decoded.width(), decoded.height()), (1280, 960));
    }

    #[test]
    fn action_card_summary_formats_counts_failures_and_duration() {
        let run = vec![
            tool(Kind::Execute, Status::Done, None),
            tool(Kind::Read, Status::Done, Some("/a/b.rs")),
            tool(Kind::Search, Status::Failed, None),
        ];
        assert_eq!(
            super::action_card_summary(&run, false, Some(12_000)),
            "3 actions · 1 failed · 12s"
        );
        assert_eq!(
            super::action_card_summary(&run[..1], false, Some(4_000)),
            "1 action · 4s"
        );
        assert_eq!(
            super::action_card_summary(&run, true, Some(5_000)),
            "Working · 5s"
        );
        assert_eq!(
            super::action_card_summary(&run, true, Some(200)),
            "Working…"
        );
    }

    #[test]
    fn short_model_name_trims_default_and_long_vendor_prefix() {
        assert_eq!(super::short_model_name("GPT-5.4 (default)"), "GPT-5.4");
        assert_eq!(super::short_model_name("Claude Sonnet 4"), "Claude Sonnet 4");
        assert_eq!(
            super::short_model_name("Claude Sonnet 4.5 Thinking"),
            "Sonnet 4.5 Thinking"
        );
    }

    #[test]
    fn turn_duration_for_run_reads_enclosing_turn_ended() {
        let blocks = vec![
            tool(Kind::Read, Status::Done, None),
            tool(Kind::Execute, Status::Done, None),
            Block::Text("Done".into()),
            Block::TurnEnded {
                at: 10_000,
                worked_ms: 8_500,
            },
        ];
        assert_eq!(super::turn_duration_for_run(&blocks, 2, false, None), Some(8_500));
        assert_eq!(super::tool_step_weights(&blocks[..2]).len(), 2);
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
