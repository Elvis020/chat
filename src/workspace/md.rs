//! A small GitHub-flavoured Markdown renderer for what agents write, carried over
//! from Gitflow without its image loading. It draws inline code in the monospace
//! font (GPUI highlights can't switch fonts, so text is built from runs) and
//! spaces blocks itself.
use super::ui::{col, row};
use crate::theme::Palette;
use gpui::prelude::FluentBuilder;
use gpui::*;
use markdown::mdast::{AlignKind, Node};
use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    ops::Range,
    rc::Rc,
};

/// Parsed Markdown is stable across layout and paint redraws caused by
/// unrelated UI animation. This deliberately retains only a recent tail: a
/// long transcript cannot evict every message that is likely to be redrawn.
const PARSE_CACHE_BUCKETS: usize = 32;
const PARSE_CACHE_ENTRIES_PER_BUCKET: usize = 8;
const PARSE_CACHE_BYTES_PER_BUCKET: usize = 16 * 1024;
const CACHEABLE_MARKDOWN_BYTES: usize = 64 * 1024;
const TEXT_CACHE_ENTRIES: usize = 32;
const TEXT_CACHE_BYTES: usize = 128 * 1024;

struct ParsedMarkdown {
    id: SharedString,
    text: String,
    ast: Rc<Node>,
}

impl ParsedMarkdown {
    fn bytes(&self) -> usize {
        self.id.len() + self.text.len()
    }
}

struct TextCacheEntry {
    hash: u64,
    text: String,
    ast: Rc<Node>,
}

struct ParseCache {
    buckets: Vec<VecDeque<ParsedMarkdown>>,
    by_text: VecDeque<TextCacheEntry>,
}

impl Default for ParseCache {
    fn default() -> Self {
        Self {
            buckets: (0..PARSE_CACHE_BUCKETS).map(|_| VecDeque::new()).collect(),
            by_text: VecDeque::new(),
        }
    }
}

impl ParseCache {
    fn get_by_text(&mut self, hash: u64, text: &str) -> Option<Rc<Node>> {
        let index = self
            .by_text
            .iter()
            .position(|entry| entry.hash == hash && entry.text == text)?;
        let entry = self
            .by_text
            .remove(index)
            .expect("matching text cache entry exists");
        let ast = entry.ast.clone();
        self.by_text.push_back(entry);
        Some(ast)
    }

    fn put_by_text(&mut self, hash: u64, text: &str, ast: Rc<Node>) {
        if let Some(index) = self
            .by_text
            .iter()
            .position(|entry| entry.hash == hash && entry.text == text)
        {
            let entry = self
                .by_text
                .remove(index)
                .expect("matching text cache entry exists");
            self.by_text.push_back(entry);
            return;
        }
        self.by_text.push_back(TextCacheEntry {
            hash,
            text: text.to_string(),
            ast,
        });
        while self.by_text.len() > TEXT_CACHE_ENTRIES
            || (self.by_text.len() > 1
                && self.by_text.iter().map(|e| e.text.len()).sum::<usize>() > TEXT_CACHE_BYTES)
        {
            self.by_text
                .pop_front()
                .expect("text cache has an entry while over budget");
        }
    }
}

fn fnv1a_hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325_u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3)
    })
}

fn cache_bucket(id: &str) -> usize {
    (fnv1a_hash(id) as usize) % PARSE_CACHE_BUCKETS
}

thread_local! {
    static PARSE_CACHE: RefCell<ParseCache> = RefCell::default();
    #[cfg(test)]
    static PARSE_COUNT: Cell<usize> = const { Cell::new(0) };
}

fn parse_markdown(text: &str) -> Result<Rc<Node>, ()> {
    #[cfg(test)]
    PARSE_COUNT.with(|count| count.set(count.get() + 1));
    let bracketed = bracket_spaced_paths(text);
    markdown::to_mdast(bracketed.as_ref(), &markdown::ParseOptions::gfm())
        .map(Rc::new)
        .map_err(|_| ())
}

/// Wrap local link and image targets containing spaces in `<…>` so GFM parses
/// them (e.g. `![a](/Users/me/Application Support/a.png)`). Fenced code blocks
/// are left untouched.
fn bracket_spaced_paths(text: &str) -> std::borrow::Cow<'_, str> {
    if !text.contains("](") {
        return text.into();
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut fence: Option<&str> = None;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim_start();
        let marker = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m));
        match (fence, marker) {
            (None, Some(m)) => fence = Some(m),
            (Some(f), Some(m))
                if f == m
                    && trimmed
                        .trim_start_matches(m.chars().next().unwrap())
                        .trim()
                        .is_empty() =>
            {
                fence = None
            }
            _ => {}
        }
        if fence.is_some() || marker.is_some() {
            out.push_str(line);
            continue;
        }
        let mut rest = line;
        while let Some(at) = rest.find("](") {
            let (head, tail) = rest.split_at(at + 2);
            out.push_str(head);
            rest = tail;
            let Some(end) = rest.find(')') else { break };
            let target = &rest[..end];
            let local = target.starts_with('/')
                || target.starts_with("~/")
                || target.starts_with("file://")
                || target.starts_with("./")
                || target.starts_with("../");
            if local
                && target.contains(' ')
                && !target.contains(['"', '\'', '<', '('])
                && !target.ends_with(' ')
            {
                out.push('<');
                out.push_str(target);
                out.push('>');
                rest = &rest[end..];
            }
        }
        out.push_str(rest);
    }
    if out == text {
        text.into()
    } else {
        out.into()
    }
}

/// Whether `text` ends inside an unclosed fenced code block (still streaming).
fn ends_in_open_fence(text: &str) -> bool {
    let mut fence: Option<(char, usize)> = None;
    for line in text.lines() {
        let trimmed = line.trim_start();
        let Some(ch) = trimmed.chars().next().filter(|c| *c == '`' || *c == '~') else {
            continue;
        };
        let count = trimmed.bytes().take_while(|&b| b == ch as u8).count();
        if count < 3 {
            continue;
        }
        let rest = trimmed[count..].trim();
        match fence {
            None => fence = Some((ch, count)),
            Some((open_ch, open_len)) if open_ch == ch && count >= open_len && rest.is_empty() => {
                fence = None;
            }
            _ => {}
        }
    }
    fence.is_some()
}

fn parsed_markdown_by_text(text: &str) -> Result<Rc<Node>, ()> {
    if text.len() > CACHEABLE_MARKDOWN_BYTES {
        return parse_markdown(text);
    }

    let hash = fnv1a_hash(text);
    PARSE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        if let Some(ast) = cache.get_by_text(hash, text) {
            return Ok(ast);
        }
        let ast = parse_markdown(text)?;
        cache.put_by_text(hash, text, ast.clone());
        Ok(ast)
    })
}

fn parsed_markdown(id: &SharedString, text: &str) -> Result<Rc<Node>, ()> {
    if text.len() > CACHEABLE_MARKDOWN_BYTES {
        return parse_markdown(text);
    }

    let hash = fnv1a_hash(text);
    PARSE_CACHE.with(|cache| {
        let mut cache = cache.borrow_mut();
        let bucket = cache_bucket(id);
        if let Some(index) = cache.buckets[bucket]
            .iter()
            .position(|entry| entry.id == *id && entry.text == text)
        {
            let entry = cache.buckets[bucket]
                .remove(index)
                .expect("matching cache entry exists");
            let ast = entry.ast.clone();
            cache.buckets[bucket].push_back(entry);
            return Ok(ast);
        }

        // Streaming text only needs its newest source under a render id; old
        // prefixes can never be shown again and would otherwise consume the
        // complete cache budget.
        while let Some(index) = cache.buckets[bucket]
            .iter()
            .position(|entry| entry.id == *id)
        {
            cache.buckets[bucket]
                .remove(index)
                .expect("matching render id exists");
        }

        let ast = if let Some(ast) = cache.get_by_text(hash, text) {
            ast
        } else {
            let ast = parse_markdown(text)?;
            cache.put_by_text(hash, text, ast.clone());
            ast
        };
        let entry = ParsedMarkdown {
            id: id.clone(),
            text: text.to_string(),
            ast: ast.clone(),
        };
        let entries = &mut cache.buckets[bucket];
        entries.push_back(entry);

        while entries.len() > PARSE_CACHE_ENTRIES_PER_BUCKET
            || (entries.len() > 1
                && entries.iter().map(ParsedMarkdown::bytes).sum::<usize>()
                    > PARSE_CACHE_BYTES_PER_BUCKET)
        {
            entries
                .pop_front()
                .expect("cache bucket has an entry while over budget");
        }
        Ok(ast)
    })
}

#[cfg(test)]
fn clear_parse_cache() {
    PARSE_CACHE.with(|cache| *cache.borrow_mut() = ParseCache::default());
    PARSE_COUNT.with(|count| count.set(0));
}

#[cfg(test)]
fn parse_count() -> usize {
    PARSE_COUNT.with(Cell::get)
}

/// How source newlines inside a paragraph read: Markdown files treat them as
/// spaces; chat messages treat them as line breaks.
#[derive(Clone, Copy, PartialEq)]
pub enum Breaks {
    #[allow(dead_code)]
    Soft,
    Hard,
}

struct Ctx {
    id: SharedString,
    next: Cell<usize>,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    breaks: Breaks,
    /// Where selections are tracked, and the block this text is.
    select: Option<(super::select::Shared, usize)>,
    segment: Cell<usize>,
    on_link: Option<OnLink>,
    /// Per-word opacity while a streaming reply reveals, and the next
    /// rendered word's index. `None` for everything else.
    fade: Option<super::reveal::Fade>,
    word: Cell<usize>,
    /// End offset of the source text when it ends inside an unclosed code fence.
    open_fence_end: Option<usize>,
    /// The Markdown file's folder when rendering a file rather than a message.
    base: Option<Rc<std::path::Path>>,
}

/// What clicking a link does; without one, only web and mail links open.
pub type OnLink = std::rc::Rc<dyn Fn(&str, &mut Window, &mut App)>;

/// Whether `url` belongs in the browser (or mail client) rather than the app.
pub fn is_web(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://") || url.starts_with("mailto:")
}

impl Ctx {
    /// Draw `styled` as `child`, selectable when the text is in the transcript.
    fn selectable(&self, layout: TextLayout, text: SharedString, child: AnyElement) -> AnyElement {
        let Some((state, block)) = &self.select else {
            return child;
        };
        let n = self.segment.get();
        self.segment.set(n + 1);
        let color = Hsla::from(rgb(self.colors.blue)).opacity(0.28);
        super::select::selectable(state, (*block, n), layout, text, child, color).into_any_element()
    }
    fn id(&self, what: &str) -> ElementId {
        let n = self.next.get();
        self.next.set(n + 1);
        ElementId::Name(format!("{}/{what}{n}", self.id).into())
    }
}

#[derive(Clone, Default)]
struct Style {
    bold: bool,
    italic: bool,
    strike: bool,
    code: bool,
    link: Option<String>,
    /// Inline file link with a leading file-kind icon and clean basename.
    file_badge: bool,
    /// Part of a mention chip, which draws its own background and border.
    chip: bool,
}

/// Space reserved before an inline file badge's basename for its 13px file-kind icon.
const FILE_LEAD: &str = "\u{a0}\u{a0}\u{a0}\u{a0}";

/// One paragraph's worth of styled text, with link ranges for click handling.
#[derive(Default)]
struct Inline {
    text: String,
    runs: Vec<(usize, Style)>,
    links: Vec<(Range<usize>, String)>,
    /// Mentions drawn as chips: their range and icon.
    chips: Vec<(Range<usize>, SharedString)>,
    /// Inline file links drawn with a leading tinted file-kind icon.
    file_badges: Vec<(Range<usize>, SharedString, super::file_kind::Tint)>,
    /// Images drawn below the text: original address, resolved target, and HTML sizing.
    images: Vec<(String, Picture, Sizing)>,
    /// How an HTML block asked its contents to line up, e.g. `<p align="center">`.
    align: Align,
    /// Whether file paths written as plain text become links.
    autolink: bool,
    /// Folder relative image paths resolve against (the Markdown file's directory).
    base: Option<Rc<std::path::Path>>,
}

/// If `url` points to a local/workspace file (not http/https/mailto/chip), return
/// `(display_label, icon_path, tint)` for rendering an inline file badge.
fn file_badge_info(url: &str, custom_label: Option<&str>) -> Option<(String, SharedString, super::file_kind::Tint)> {
    if is_web(url) || url.starts_with("chip:") || url.starts_with('#') {
        return None;
    }
    let raw = url.strip_prefix("file://").unwrap_or(url);
    let raw_no_anchor = raw.split('#').next().unwrap_or(raw);
    let raw_no_query = raw_no_anchor.split('?').next().unwrap_or(raw_no_anchor);
    if raw_no_query.is_empty() || raw_no_query.contains("://") {
        return None;
    }
    // Strip trailing `:line` or `:line:col` / `:line-line` suffix to inspect filename.
    let mut clean = raw_no_query;
    let mut line_suffix = String::new();
    for _ in 0..2 {
        if let Some((head, tail)) = clean.rsplit_once(':')
            && !tail.is_empty()
            && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-')
        {
            line_suffix = format!(":{tail}{line_suffix}");
            clean = head;
        } else {
            break;
        }
    }
    let path = std::path::Path::new(clean);
    let file_name = path.file_name().and_then(|n| n.to_str())?;
    let looks_like_file = file_name.contains('.')
        || matches!(
            file_name.to_ascii_lowercase().as_str(),
            "makefile" | "dockerfile" | "containerfile" | "justfile" | "rakefile" | "gemfile" | "procfile" | "license" | "readme"
        );
    if !looks_like_file {
        return None;
    }
    let (icon, tint) = super::file_kind::file_kind(path);
    let display = match custom_label.map(str::trim).filter(|s| !s.is_empty()) {
        Some(lbl) if !lbl.contains('/') && !lbl.contains('\\') => lbl.to_string(),
        _ => format!("{file_name}{line_suffix}"),
    };
    Some((display, icon, tint))
}

impl Inline {
    fn push(&mut self, s: &str, style: &Style) {
        if s.is_empty() {
            return;
        }
        let start = self.text.len();
        self.text.push_str(s);
        self.runs.push((s.len(), style.clone()));
        if let Some(url) = &style.link {
            match self.links.last_mut() {
                Some((r, u)) if u == url && r.end == start => r.end = self.text.len(),
                _ => self.links.push((start..self.text.len(), url.clone())),
            }
        }
    }
    /// Push an inline file badge with a leading tinted file-kind icon and clickable basename.
    fn push_file_badge(
        &mut self,
        url: String,
        display: &str,
        icon: SharedString,
        tint: super::file_kind::Tint,
        style: &Style,
    ) {
        let start = self.text.len();
        let badge_style = Style {
            code: false,
            link: Some(url),
            file_badge: true,
            ..style.clone()
        };
        let shown = display.replace(' ', "\u{a0}");
        self.push(&format!("{FILE_LEAD}{shown}"), &badge_style);
        self.file_badges.push((start..self.text.len(), icon, tint));
    }

    /// `s`, with any file paths in it linked to themselves.
    fn push_linking_paths(&mut self, s: &str, style: &Style) {
        if !self.autolink || style.link.is_some() || style.chip {
            return self.push(s, style);
        }
        let mut at = 0;
        for span in path_spans(s) {
            self.push(&s[at..span.start], style);
            let raw = &s[span.clone()];
            if let Some((display, icon, tint)) = file_badge_info(raw, None) {
                self.push_file_badge(raw.to_string(), &display, icon, tint, style);
            } else {
                self.push(raw, &Style { link: Some(raw.to_string()), ..style.clone() });
            }
            at = span.end;
        }
        self.push(&s[at..], style);
    }
    fn walk(&mut self, nodes: &[Node], style: &Style, breaks: Breaks) {
        for n in nodes {
            match n {
                Node::Text(t) => match breaks {
                    Breaks::Soft => self.push_linking_paths(&t.value.replace('\n', " "), style),
                    Breaks::Hard => self.push_linking_paths(&t.value, style),
                },
                Node::Break(_) => self.push("\n", style),
                Node::InlineCode(c) => {
                    let code = Style {
                        code: true,
                        ..style.clone()
                    };
                    match spaced_path(&c.value) {
                        Some(path) if self.autolink && style.link.is_none() && !style.chip => {
                            self.push(&c.value, &Style { link: Some(path.to_string()), ..code })
                        }
                        _ => self.push_linking_paths(&c.value, &code),
                    }
                }
                Node::Strong(s) => self.walk(
                    &s.children,
                    &Style {
                        bold: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::Emphasis(e) => self.walk(
                    &e.children,
                    &Style {
                        italic: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                Node::Delete(d) => self.walk(
                    &d.children,
                    &Style {
                        strike: true,
                        ..style.clone()
                    },
                    breaks,
                ),
                // A mention from the composer: `[name](<chip:icon|sent>)`.
                Node::Link(l) if l.url.starts_with("chip:") => {
                    let icon = l.url["chip:".len()..].split('|').next().unwrap_or_default().to_string();
                    let mut name = Inline::default();
                    name.walk(&l.children, &Style::default(), Breaks::Soft);
                    let start = self.text.len();
                    let chip = Style { chip: true, ..Style::default() };
                    let shown = name.text.replace(' ', "\u{a0}");
                    self.push(&format!("{}{shown}{}", super::mentions::LEAD, super::mentions::TRAIL), &chip);
                    self.chips.push((start..self.text.len(), icon.into()));
                }
                Node::Link(l) => {
                    let mut label = Inline::default();
                    label.walk(&l.children, &Style::default(), Breaks::Soft);
                    if let Some((display, icon, tint)) = file_badge_info(&l.url, Some(&label.text)) {
                        self.push_file_badge(l.url.clone(), &display, icon, tint, style);
                    } else {
                        self.walk(
                            &l.children,
                            &Style {
                                link: Some(l.url.clone()),
                                ..style.clone()
                            },
                            breaks,
                        );
                    }
                }
                Node::LinkReference(l) => self.walk(&l.children, style, breaks),
                Node::Image(i) if let Some(picture) = Picture::find(&i.url, self.base.as_deref()) => {
                    self.images.push((i.url.clone(), picture, Sizing::default()));
                }
                Node::Image(i) => self.push(
                    &format!("[{}]", if i.alt.is_empty() { "image" } else { &i.alt }),
                    &Style {
                        link: Some(i.url.clone()),
                        ..style.clone()
                    },
                ),
                Node::Html(h) => {
                    let lower = h.value.to_ascii_lowercase();
                    if lower.starts_with("<br") {
                        self.push("\n", style);
                    }
                    if self.align == Align::Left {
                        let detected = html_align(&h.value);
                        if detected != Align::Left {
                            self.align = detected;
                        }
                    }
                    for (src, _alt, sizing) in html_images(&h.value) {
                        if let Some(picture) = Picture::find(&src, self.base.as_deref()) {
                            self.images.push((src, picture, sizing));
                        }
                    }
                }
                other => {
                    if let Some(children) = other.children() {
                        self.walk(children, style, breaks);
                    }
                }
            }
        }
    }
    fn element(mut self, cx: &Ctx) -> AnyElement {
        let images = std::mem::take(&mut self.images);
        if images.is_empty() {
            return self.text_element(cx);
        }
        let align = self.align;
        let text = (!self.text.trim().is_empty()).then(|| {
            let text = self.text_element(cx);
            match align {
                Align::Left => text,
                Align::Center => div().w_full().text_center().child(text).into_any_element(),
                Align::Right => div().w_full().text_right().child(text).into_any_element(),
            }
        });
        // A Markdown file lays its images out as GitHub does: each at its own
        // size (or the one its tag asks for), clamped to page width, side by
        // side while they fit.
        if cx.base.is_some() {
            let pictures = row()
                .w_full()
                .flex_wrap()
                .gap_1()
                .map(|d| match align {
                    Align::Left => d,
                    Align::Center => d.justify_center(),
                    Align::Right => d.justify_end(),
                })
                .children(
                    images
                        .into_iter()
                        .map(|(url, picture, sizing)| page_image(url, picture, sizing, cx)),
                );
            return col()
                .w_full()
                .gap_2()
                .children(text)
                .child(pictures)
                .into_any_element();
        }
        col()
            .w_full()
            .gap_2()
            .children(text)
            .children(images.into_iter().map(|(url, picture, _)| match picture {
                Picture::Local(path) => image(url, path, cx),
                Picture::Svg(path) => svg_image(&path, cx),
            }))
            .into_any_element()
    }
    fn text_element(mut self, cx: &Ctx) -> AnyElement {
        let colors = cx.colors;
        let runs = self
            .runs
            .iter()
            .map(|(len, s)| TextRun {
                len: *len,
                font: Font {
                    family: if (s.code || s.chip) && !s.file_badge {
                        cx.mono.clone()
                    } else {
                        crate::theme::ui_font()
                    },
                    features: FontFeatures::default(),
                    fallbacks: None,
                    weight: if s.bold {
                        FontWeight::SEMIBOLD
                    } else if s.file_badge {
                        FontWeight::MEDIUM
                    } else {
                        FontWeight::NORMAL
                    },
                    style: if s.italic { FontStyle::Italic } else { FontStyle::Normal },
                },
                color: rgb(if s.link.is_some() {
                    colors.blue
                } else {
                    colors.text
                })
                .into(),
                background_color: ((s.code || s.chip) && !s.file_badge).then(|| rgb(colors.hover).into()),
                underline: (s.link.is_some() && !s.file_badge).then(|| UnderlineStyle {
                    thickness: px(1.),
                    color: Some(Hsla::from(rgb(colors.blue)).opacity(0.4)),
                    wavy: false,
                }),
                strikethrough: s.strike.then(|| StrikethroughStyle {
                    thickness: px(1.),
                    color: None,
                }),
            })
            .collect::<Vec<_>>();
        let runs = match &cx.fade {
            Some(fade) => fade_runs(&self.text, runs, fade, &cx.word),
            None => runs,
        };
        let text = SharedString::from(self.text);
        let styled = StyledText::new(text.clone()).with_runs(runs);
        let layout = styled.layout().clone();
        let chips = std::mem::take(&mut self.chips);
        let file_badges: Vec<(Range<usize>, SharedString, Hsla)> = std::mem::take(&mut self.file_badges)
            .into_iter()
            .map(|(range, icon, tint)| (range, icon, rgb(tint.color(colors)).into()))
            .collect();
        let wrap = |child: AnyElement| -> AnyElement {
            if chips.is_empty() && file_badges.is_empty() {
                return child;
            }
            Chips {
                child,
                layout: layout.clone(),
                chips: chips.clone(),
                file_badges: file_badges.clone(),
                border: rgb(colors.border).into(),
                ink: rgb(colors.muted).into(),
            }
            .into_any_element()
        };
        if self.links.is_empty() {
            return cx.selectable(layout.clone(), text, wrap(styled.into_any_element()));
        }
        let (ranges, urls): (Vec<_>, Vec<_>) = self.links.into_iter().unzip();
        let on_link = cx.on_link.clone();
        let linked = InteractiveText::new(cx.id("text"), styled)
            .on_click(ranges, move |ix, window, cx| {
                let Some(url) = urls.get(ix) else { return };
                match &on_link {
                    Some(f) => f(url, window, cx),
                    None if is_web(url) => cx.open_url(url),
                    None => {}
                }
            })
            .into_any_element();
        cx.selectable(layout.clone(), text, wrap(linked))
    }
}

/// `runs` with the still-fading words of `text` drawn with a left-to-right
/// soft-mask opacity gradient. Words are counted from `word` on, in rendered
/// order, and `word` moves past them. Runs split only around faded words, so
/// settled text keeps its runs untouched.
fn fade_runs(text: &str, runs: Vec<TextRun>, fade: &super::reveal::Fade, word: &Cell<usize>) -> Vec<TextRun> {
    const SOFT_MASK_SPREAD: f32 = 0.45;
    let mut dim: Vec<(Range<usize>, f32)> = Vec::new();
    let mut n = word.get();
    let mut start = None;
    for (i, c) in text.char_indices().chain(std::iter::once((text.len(), ' '))) {
        if !c.is_whitespace() {
            start.get_or_insert(i);
            continue;
        }
        let Some(s) = start.take() else { continue };
        let alpha = fade.opacity(n);
        n += 1;
        if alpha >= 1. {
            continue;
        }
        if alpha <= 0. {
            match dim.last_mut() {
                Some((range, a)) if *a == 0. => range.end = i,
                _ => dim.push((s..i, 0.)),
            }
            continue;
        }
        let slice = &text[s..i];
        let count = slice.chars().count();
        if count <= 1 {
            dim.push((s..i, alpha));
            continue;
        }
        let denom = (count - 1) as f32;
        for (k, (off, ch)) in slice.char_indices().enumerate() {
            let frac = k as f32 / denom;
            let t = (alpha * (1. + SOFT_MASK_SPREAD) - frac * SOFT_MASK_SPREAD).clamp(0., 1.);
            let char_alpha = t * t * (3. - 2. * t);
            let ch_start = s + off;
            let ch_end = ch_start + ch.len_utf8();
            if char_alpha >= 1. {
                continue;
            }
            match dim.last_mut() {
                Some((range, a)) if range.end == ch_start && (*a - char_alpha).abs() < 0.01 => {
                    range.end = ch_end;
                }
                _ => dim.push((ch_start..ch_end, char_alpha)),
            }
        }
    }
    word.set(n);
    if dim.is_empty() {
        return runs;
    }
    let mut out = Vec::with_capacity(runs.len() + dim.len() * 2);
    let (mut at, mut d) = (0, 0);
    for run in runs {
        let end = at + run.len;
        let mut pos = at;
        while pos < end {
            while d < dim.len() && dim[d].0.end <= pos {
                d += 1;
            }
            let (next, alpha) = match dim.get(d) {
                Some((range, alpha)) if range.start <= pos => (range.end.min(end), *alpha),
                Some((range, _)) => (range.start.min(end), 1.),
                None => (end, 1.),
            };
            let mut piece = run.clone();
            piece.len = next - pos;
            if alpha < 1. {
                piece.color = piece.color.opacity(alpha);
                piece.background_color = piece.background_color.map(|c| c.opacity(alpha));
                if let Some(underline) = &mut piece.underline {
                    underline.color = underline.color.map(|c| c.opacity(alpha));
                }
            }
            out.push(piece);
            pos = next;
        }
        at = end;
    }
    out
}

/// Text with mention chips and inline file-badge icons drawn over it.
struct Chips {
    child: AnyElement,
    layout: TextLayout,
    chips: Vec<(Range<usize>, SharedString)>,
    file_badges: Vec<(Range<usize>, SharedString, Hsla)>,
    border: Hsla,
    ink: Hsla,
}

impl IntoElement for Chips {
    type Element = Self;
    fn into_element(self) -> Self {
        self
    }
}

impl Element for Chips {
    type RequestLayoutState = ();
    type PrepaintState = ();
    fn id(&self) -> Option<ElementId> {
        None
    }
    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }
    fn request_layout(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, window: &mut Window, cx: &mut App) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }
    fn prepaint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.prepaint(window, cx);
    }
    fn paint(&mut self, _: Option<&GlobalElementId>, _: Option<&InspectorElementId>, _: Bounds<Pixels>, _: &mut (), _: &mut (), window: &mut Window, cx: &mut App) {
        self.child.paint(window, cx);
        let line = self.layout.line_height();
        for (range, icon) in &self.chips {
            let lead = range.start + super::mentions::LEAD.len();
            let (Some(start), Some(end), Some(name)) = (
                self.layout.position_for_index(range.start),
                self.layout.position_for_index(range.end),
                self.layout.position_for_index(lead),
            ) else {
                continue;
            };
            // A chip split across lines is left as highlighted text.
            if start.y != end.y {
                continue;
            }
            let chip = Bounds::from_corners(point(start.x, start.y + px(1.)), point(end.x, start.y + line - px(1.)));
            window.paint_quad(quad(chip, px(4.), transparent_black(), px(1.), self.border, BorderStyle::Solid));
            let room = name.x - start.x;
            let size = px(12.).min(room - px(4.)).max(px(8.));
            let at = point(start.x + (room - size) / 2., chip.center().y - size / 2.);
            let _ = window.paint_svg(Bounds { origin: at, size: Size { width: size, height: size } }, icon.clone(), TransformationMatrix::unit(), self.ink, cx);
        }
        for (range, icon, color) in &self.file_badges {
            let lead = range.start + FILE_LEAD.len();
            let (Some(start), Some(name)) = (
                self.layout.position_for_index(range.start),
                self.layout.position_for_index(lead),
            ) else {
                continue;
            };
            if start.y != name.y {
                continue;
            }
            let room = (name.x - start.x).max(px(0.));
            let size = px(13.).min(room - px(2.)).max(px(9.));
            let at = point(start.x + ((room - size) / 2.).max(px(0.)), start.y + (line - size) / 2.);
            let _ = window.paint_svg(
                Bounds {
                    origin: at,
                    size: Size {
                        width: size,
                        height: size,
                    },
                },
                icon.clone(),
                TransformationMatrix::unit(),
                *color,
                cx,
            );
        }
    }
}

#[derive(Debug, PartialEq)]
enum Picture {
    Local(std::path::PathBuf),
    /// An SVG file, rasterized offline via `resvg` so colors render accurately.
    Svg(std::path::PathBuf),
}

fn is_raster_image(path: &std::path::Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| {
            matches!(
                e.to_ascii_lowercase().as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff"
            )
        })
}

impl Picture {
    /// Resolve a local image address: absolute path, `~/…`, `file://…`, or
    /// (when rendering a Markdown file) relative to `base`.
    fn find(url: &str, base: Option<&std::path::Path>) -> Option<Picture> {
        if let Some(path) = crate::agent::local_image(url) {
            return Some(Picture::Local(path));
        }
        let url = url
            .strip_prefix('<')
            .and_then(|u| u.strip_suffix('>'))
            .unwrap_or(url);
        // `#anchor` and `?raw=true` do not identify a different file on disk.
        let url = url.split(['#', '?']).next().unwrap_or_default();
        if url.is_empty() || url.starts_with("data:") {
            return None;
        }
        let (raw, is_file_uri) = match url.strip_prefix("file://") {
            Some(rest) => (rest, true),
            None => (url, false),
        };
        if !is_file_uri && raw.contains("://") {
            return None;
        }
        let decoded = raw.replace("%20", " ");
        let path = if let Some(rest) = decoded.strip_prefix("~/") {
            std::env::home_dir()?.join(rest)
        } else {
            let p = std::path::Path::new(&decoded);
            if p.is_absolute() {
                p.to_path_buf()
            } else {
                let base = base?;
                base.join(p.strip_prefix("./").unwrap_or(p))
            }
        };
        if !path.is_file() {
            return None;
        }
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        if ext == "svg" {
            Some(Picture::Svg(path))
        } else {
            is_raster_image(&path).then_some(Picture::Local(path))
        }
    }
}

/// How an HTML block aligns its contents.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Align {
    #[default]
    Left,
    Center,
    Right,
}

/// Explicit dimensions requested by an HTML `<img>` tag.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Sizing {
    width: Option<Extent>,
    height: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Extent {
    Px(f32),
    /// Fraction of the page width (`0.0..=1.0`).
    Part(f32),
}

impl Extent {
    fn parse(value: &str) -> Option<Extent> {
        let value = value.trim();
        if let Some(percent) = value.strip_suffix('%') {
            let p: f32 = percent.trim().parse().ok()?;
            return (p > 0.).then(|| Extent::Part((p / 100.).min(1.)));
        }
        let n: f32 = value.strip_suffix("px").unwrap_or(value).trim().parse().ok()?;
        (n > 0.).then_some(Extent::Px(n))
    }
}

/// Detect horizontal alignment requested by `align="…"`, `text-align: …`, or `<center>`.
fn html_align(html: &str) -> Align {
    let squeezed: String = html
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\''))
        .collect();
    let asks = |side: &str| {
        squeezed.contains(&format!("align={side}"))
            || squeezed.contains(&format!("text-align:{side}"))
    };
    if asks("center") || squeezed.starts_with("<center") {
        Align::Center
    } else if asks("right") {
        Align::Right
    } else {
        Align::Left
    }
}

/// Extract each `<img>` tag's `(src, alt, sizing)` from an HTML snippet.
fn html_images(html: &str) -> Vec<(String, String, Sizing)> {
    let lower = html.to_ascii_lowercase();
    let mut out = Vec::new();
    let mut at = 0;
    while let Some(start) = lower[at..].find("<img").map(|i| at + i) {
        let end = lower[start..].find('>').map_or(html.len(), |i| start + i);
        let (tag, tag_lower) = (&html[start..end], &lower[start..end]);
        let attr = |name: &str| -> Option<String> {
            // Match ` src=` but not `data-src=`: require preceding whitespace.
            let i = tag_lower
                .match_indices(name)
                .find(|(i, _)| tag_lower[..*i].ends_with(char::is_whitespace))?
                .0;
            let rest = tag[i + name.len()..].trim_start().strip_prefix('=')?.trim_start();
            Some(match rest.chars().next()? {
                q @ ('"' | '\'') => rest[1..].split(q).next()?.to_string(),
                _ => rest
                    .split(|c: char| c.is_whitespace() || c == '/')
                    .next()?
                    .to_string(),
            })
        };
        if let Some(src) = attr("src").filter(|s| !s.is_empty()) {
            let sizing = Sizing {
                width: attr("width").and_then(|w| Extent::parse(&w)),
                height: attr("height").and_then(|h| match Extent::parse(&h)? {
                    Extent::Px(h) => Some(h),
                    Extent::Part(_) => None,
                }),
            };
            out.push((src, attr("alt").unwrap_or_default(), sizing));
        }
        at = end;
    }
    out
}

fn image_size(path: &std::path::Path) -> Option<(f32, f32)> {
    let (w, h) = image::image_dimensions(path).ok()?;
    Some((w as f32, h as f32))
}

/// An image on a Markdown page, laid out at requested or natural size and clamped to page width.
fn page_image(url: String, picture: Picture, sizing: Sizing, cx: &Ctx) -> AnyElement {
    let id = cx.id("image");
    let selector: SharedString = format!("md-image {url}").into();
    match picture {
        Picture::Local(path) => {
            let natural = image_size(&path);
            sized(img(path), natural, sizing, id, selector)
        }
        Picture::Svg(path) => match super::mermaid::rasterize_svg_file(&path, 2400) {
            Some(png) => {
                let natural = super::mermaid::svg_size_file(&path).or_else(|| {
                    image_size(&png).map(|(w, h)| {
                        (
                            w / super::mermaid::RENDER_SCALE,
                            h / super::mermaid::RENDER_SCALE,
                        )
                    })
                });
                sized(img(png), natural, sizing, id, selector)
            }
            None => div()
                .text_color(rgb(cx.colors.quiet))
                .child(format!(
                    "[{}]",
                    path.file_name().unwrap_or_default().to_string_lossy()
                ))
                .into_any_element(),
        },
    }
}

/// Frame `picture` at its requested or natural width, clamped to `max_w_full()`,
/// preserving aspect ratio (or stretching when both width and height in px are given).
fn sized(
    picture: Img,
    natural: Option<(f32, f32)>,
    sizing: Sizing,
    id: ElementId,
    selector: SharedString,
) -> AnyElement {
    let Some((w, h)) = natural.filter(|(w, h)| *w > 0. && *h > 0.) else {
        return div()
            .id(id)
            .debug_selector(move || selector.to_string())
            .max_w_full()
            .child(picture.max_w_full())
            .into_any_element();
    };
    let aspect = match sizing {
        Sizing {
            width: Some(Extent::Px(sw)),
            height: Some(sh),
        } => sh / sw,
        _ => h / w,
    };
    let frame = div()
        .id(id)
        .debug_selector(move || selector.to_string())
        .flex_shrink_0()
        .max_w_full();
    let frame = match sizing {
        Sizing {
            width: Some(Extent::Px(sw)),
            ..
        } => frame.w(px(sw)),
        Sizing {
            width: Some(Extent::Part(part)),
            ..
        } => frame.w(relative(part)),
        Sizing {
            width: None,
            height: Some(sh),
        } => frame.w(px(sh / aspect)),
        Sizing {
            width: None,
            height: None,
        } => frame.w(px(w)),
    };
    frame
        .relative()
        .map(|mut d| {
            d.style().aspect_ratio = Some(1. / aspect);
            d
        })
        .child(
            picture
                .absolute()
                .top_0()
                .left_0()
                .size_full()
                .object_fit(ObjectFit::Fill),
        )
        .into_any_element()
}

/// An SVG file rasterized offline for display in a chat message.
fn svg_image(path: &std::path::Path, cx: &Ctx) -> AnyElement {
    let Some(png) = super::mermaid::rasterize_svg_file(path, 2400) else {
        return div()
            .text_color(rgb(cx.colors.quiet))
            .child(format!(
                "[{}]",
                path.file_name().unwrap_or_default().to_string_lossy()
            ))
            .into_any_element();
    };
    let natural = super::mermaid::svg_size_file(path).or_else(|| {
        image_size(&png).map(|(w, h)| {
            (
                w / super::mermaid::RENDER_SCALE,
                h / super::mermaid::RENDER_SCALE,
            )
        })
    });
    let width = natural.map(|(w, _)| w.min(560.));
    let sizing = Sizing {
        width: width.map(Extent::Px),
        height: None,
    };
    row()
        .w_full()
        .child(sized(
            img(png),
            natural,
            sizing,
            cx.id("svg"),
            "md-svg".into(),
        ))
        .into_any_element()
}

/// An image in the transcript, at most a comfortable size; clicking it opens
/// it in a tab, as its link would.
fn image(url: String, path: std::path::PathBuf, cx: &Ctx) -> AnyElement {
    let on_link = cx.on_link.clone();
    div()
        .id(cx.id("image"))
        .flex_shrink_0()
        .max_w_full()
        .rounded(px(6.))
        .overflow_hidden()
        .border_1()
        .border_color(rgb(cx.colors.border))
        .cursor_pointer()
        .on_click(move |_, window, cx| {
            if let Some(f) = &on_link {
                f(&url, window, cx);
            }
        })
        .child(img(path).max_w(px(560.)).max_h(px(420.)).object_fit(ObjectFit::Contain))
        .into_any_element()
}

fn inline(nodes: &[Node], cx: &Ctx) -> AnyElement {
    inline_styled(nodes, &Style::default(), cx)
}

fn inline_styled(nodes: &[Node], style: &Style, cx: &Ctx) -> AnyElement {
    let mut i = Inline {
        autolink: cx.on_link.is_some(),
        base: cx.base.clone(),
        ..Inline::default()
    };
    i.walk(nodes, style, cx.breaks);
    i.element(cx)
}

/// How wide each column of a table should be, as fractions of the whole: by
/// its longest cell, within limits so short columns stay readable and long
/// ones wrap instead of crowding the rest out.
fn column_widths(t: &markdown::mdast::Table) -> Vec<f32> {
    let mut longest: Vec<usize> = Vec::new();
    for tr in &t.children {
        let Node::TableRow(tr) = tr else { continue };
        for (c, cell) in tr.children.iter().enumerate() {
            let mut i = Inline::default();
            i.walk(cell.children().map(Vec::as_slice).unwrap_or_default(), &Style::default(), Breaks::Soft);
            let len = i.text.chars().count();
            if c >= longest.len() {
                longest.resize(c + 1, 0);
            }
            longest[c] = longest[c].max(len);
        }
    }
    let weights: Vec<f32> = longest.iter().map(|&n| n.clamp(6, 40) as f32).collect();
    let total: f32 = weights.iter().sum();
    weights.iter().map(|w| w / total.max(1.)).collect()
}

/// Text inside HTML blocks (e.g. `<details>`), without the tags.
fn strip_tags(html: &str) -> String {
    let mut out = String::new();
    let mut tag = false;
    for c in html.chars() {
        match c {
            '<' => tag = true,
            '>' => tag = false,
            c if !tag => out.push(c),
            _ => {}
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// How long a code block's copy button says "Copied" after a click.
const COPIED_FOR: std::time::Duration = std::time::Duration::from_millis(1500);

thread_local! {
    /// The copy button clicked last and when. Rendering here is stateless, so the
    /// button finds its feedback by its element id, which is stable across frames.
    static COPIED: std::cell::RefCell<Option<(ElementId, std::time::Instant)>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn recently_copied(id: &ElementId) -> bool {
    COPIED.with_borrow(|c| matches!(c, Some((at, when)) if at == id && when.elapsed() < COPIED_FOR))
}

/// Show the check on `id`'s button, then redraw once it should go back to "Copy".
pub(super) fn mark_copied(id: ElementId, cx: &mut App) {
    COPIED.set(Some((id, std::time::Instant::now())));
    cx.refresh_windows();
    cx.spawn(async move |cx| {
        cx.background_executor().timer(COPIED_FOR).await;
        let _ = cx.update(|cx| cx.refresh_windows());
    })
    .detach();
}

fn copy_button(
    code: String,
    copy_id: ElementId,
    copied: bool,
    label: &'static str,
    colors: Palette,
) -> impl IntoElement {
    row()
        .id(copy_id.clone())
        .h(px(22.))
        .gap(px(4.))
        .px(px(6.))
        .rounded(px(5.))
        .text_color(rgb(if copied { colors.green } else { colors.muted }))
        .cursor_pointer()
        .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
        .when(copied, |d| {
            d.child(
                super::ui::icon(gpui_component::IconName::Check)
                    .size(px(11.))
                    .text_color(rgb(colors.green)),
            )
        })
        .child(if copied { "Copied" } else { label })
        .on_click(move |_, _, cx| {
            cx.write_to_clipboard(ClipboardItem::new_string(code.clone()));
            mark_copied(copy_id.clone(), cx);
        })
}

/// A rendered Mermaid diagram framed like a code block, with a Copy Source button.
fn mermaid_block(
    path: std::path::PathBuf,
    code: String,
    copy_id: ElementId,
    copied: bool,
    cx: &Ctx,
) -> AnyElement {
    let colors = cx.colors;
    let natural = image_size(&path).map(|(w, h)| {
        (
            w / super::mermaid::RENDER_SCALE,
            h / super::mermaid::RENDER_SCALE,
        )
    });
    div()
        .w_full()
        .rounded(px(10.))
        .border_1()
        .border_color(rgb(colors.row_border))
        .bg(rgb(colors.panel))
        .overflow_hidden()
        .group("code")
        .child(
            row()
                .h(px(28.))
                .px_3()
                .border_b_1()
                .border_color(rgb(colors.row_border))
                .font_family(cx.mono.clone())
                .text_size(px(crate::theme::scaled_mono(11.)))
                .text_color(rgb(colors.quiet))
                .child("mermaid")
                .child(div().flex_1())
                .child(copy_button(code, copy_id, copied, "Copy Source", colors)),
        )
        .child(
            div()
                .id(cx.id("mermaid"))
                .debug_selector(|| "mermaid-diagram".into())
                .w_full()
                .flex()
                .justify_center()
                .p(px(12.))
                .child(sized(
                    img(path),
                    natural,
                    Sizing::default(),
                    cx.id("mermaid-picture"),
                    "mermaid-picture".into(),
                )),
        )
        .into_any_element()
}

fn blocks(nodes: &[Node], cx: &Ctx) -> Vec<AnyElement> {
    nodes.iter().filter_map(|n| block(n, cx)).collect()
}

fn block(node: &Node, cx: &Ctx) -> Option<AnyElement> {
    let colors = cx.colors;
    Some(match node {
        Node::Paragraph(p) => div().w_full().line_height(relative(1.55)).child(inline(&p.children, cx)).into_any_element(),
        Node::Heading(h) => {
            let size = crate::theme::scaled_ui(match h.depth {
                1 => 19.,
                2 => 16.5,
                3 => 14.5,
                _ => 13.5,
            });
            div()
                .w_full()
                .pt(px(if h.depth <= 2 { 6. } else { 2. }))
                .text_size(px(size))
                .line_height(relative(if h.depth <= 2 { 1.25 } else { 1.35 }))
                .font_weight(FontWeight::SEMIBOLD)
                .when(h.depth <= 2, |d| d.pb(px(6.)).border_b_1().border_color(rgb(colors.row_border)))
                .child(inline(&h.children, cx))
                .into_any_element()
        }
        Node::List(l) => {
            let start = l.start.unwrap_or(1);
            let mut list = col().w_full().gap(px(if l.spread { 8. } else { 3. }));
            for (i, item) in l.children.iter().enumerate() {
                let Node::ListItem(item) = item else { continue };
                let marker = match item.checked {
                    Some(done) => div()
                        .mt(px(3.))
                        .size(px(13.))
                        .rounded(px(3.))
                        .border_1()
                        .border_color(rgb(if done { colors.green } else { colors.border }))
                        .when(done, |d| d.bg(rgb(colors.green)))
                        .into_any_element(),
                    None if l.ordered => div()
                        .text_color(rgb(colors.muted))
                        .child(format!("{}.", start as usize + i))
                        .into_any_element(),
                    None => div().text_color(rgb(colors.muted)).child("•").into_any_element(),
                };
                list = list.child(
                    div()
                        .flex()
                        .items_start()
                        .gap_2()
                        .child(div().w(px(18.)).flex_shrink_0().flex().justify_end().line_height(relative(1.55)).child(marker))
                        .child(col().flex_1().min_w_0().gap(px(6.)).children(blocks(&item.children, cx))),
                );
            }
            list.into_any_element()
        }
        Node::Code(c) => {
            let code = c.value.clone();
            let copy_id = cx.id("copy");
            let copied = recently_copied(&copy_id);
            let streaming = cx
                .open_fence_end
                .is_some_and(|end| c.position.as_ref().is_some_and(|p| p.end.offset >= end));
            // Mermaid fences draw as diagrams once complete; streaming or
            // unparseable blocks stay as syntax-highlighted source code.
            if !streaming
                && c.lang.as_deref().is_some_and(super::mermaid::is_mermaid)
                && let Some(path) = super::mermaid::render_mermaid(&c.value, colors.dark)
            {
                return Some(mermaid_block(path, code, copy_id, copied, cx));
            }
            // Fenced blocks that name a language get its colours.
            let styles = c.lang.as_deref().and_then(|lang| super::syntax::cached(lang, &c.value));
            let lines = super::syntax::lines(&c.value);
            div()
                .w_full()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(colors.row_border))
                .bg(rgb(colors.panel))
                .overflow_hidden()
                .child(
                    row()
                        .h(px(28.))
                        .px_3()
                        .border_b_1()
                        .border_color(rgb(colors.row_border))
                        .font_family(cx.mono.clone())
                        .text_size(px(crate::theme::scaled_mono(11.)))
                        .text_color(rgb(colors.quiet))
                        .child(c.lang.as_deref().unwrap_or("text").to_string())
                        .child(div().flex_1())
                        .child(copy_button(code, copy_id, copied, "Copy", colors)),
                )
                .child(
                    div()
                        .id(cx.id("code"))
                        .w_full()
                        .overflow_x_scroll()
                        // A sideways swipe scrolls the code; the page keeps vertical ones.
                        .map(|mut d| {
                            d.style().restrict_scroll_to_axis = Some(true);
                            d
                        })
                        .flex()
                        .font_family(cx.mono.clone())
                        .text_size(cx.mono_size)
                        .line_height(relative(1.5))
                        .text_color(rgb(colors.code))
                        // Lines keep their full width, so long ones scroll rather than clip.
                        .child(col().flex_shrink_0().p(px(10.)).children(lines.into_iter().enumerate().map(|(n, line)| {
                            let marks = styles.as_ref().and_then(|s| s.line(colors.dark, n)).cloned().unwrap_or_default();
                            let styled = StyledText::new(line.clone()).with_highlights(marks);
                            let layout = styled.layout().clone();
                            div().whitespace_nowrap().min_h(px(4.)).child(cx.selectable(layout, line, styled.into_any_element()))
                        }))),
                )
                .into_any_element()
        }
        Node::Blockquote(b) => col()
            .w_full()
            .gap(px(8.))
            .pl_3()
            .border_l_2()
            .border_color(rgb(colors.border))
            .text_color(rgb(colors.muted))
            .children(blocks(&b.children, cx))
            .into_any_element(),
        Node::ThematicBreak(_) => div().w_full().h(px(1.)).bg(rgb(colors.border)).into_any_element(),
        Node::Table(t) => {
            let widths = column_widths(t);
            let mut table = col()
                .w_full()
                .rounded(px(10.))
                .border_1()
                .border_color(rgb(colors.border))
                .overflow_hidden();
            for (r, tr) in t.children.iter().enumerate() {
                let Node::TableRow(tr) = tr else { continue };
                let header = r == 0;
                let style = Style { bold: header, ..Style::default() };
                let mut line = row()
                    .w_full()
                    .map(|mut d| {
                        // Every cell as tall as the row, so the column rules run its full height.
                        d.style().align_items = Some(AlignItems::Stretch);
                        d
                    })
                    .when(!header, |d| d.border_t_1().border_color(rgb(colors.row_border)))
                    .when(header, |d| d.bg(rgb(colors.chrome)));
                for (c, cell) in tr.children.iter().enumerate() {
                    let Node::TableCell(cell) = cell else { continue };
                    let align = t.align.get(c).copied().unwrap_or(AlignKind::None);
                    line = line.child(
                        // A block, not a flex row, so the text wraps to the cell's width.
                        div()
                            .w(relative(widths.get(c).copied().unwrap_or(0.)))
                            .flex_shrink_0()
                            .min_w_0()
                            .px_2()
                            .py(px(5.))
                            .when(c > 0, |d| d.border_l_1().border_color(rgb(colors.row_border)))
                            .map(|d| match align {
                                AlignKind::Center => d.text_center(),
                                AlignKind::Right => d.text_right(),
                                _ => d,
                            })
                            .child(inline_styled(&cell.children, &style, cx)),
                    );
                }
                table = table.child(line);
            }
            table.into_any_element()
        }
        Node::Html(h) => {
            let text = strip_tags(&h.value);
            // READMEs put their logos and screenshots in `<img>` tags.
            let images: Vec<_> = html_images(&h.value)
                .into_iter()
                .filter_map(|(src, _alt, sizing)| {
                    Some((src.clone(), Picture::find(&src, cx.base.as_deref())?, sizing))
                })
                .collect();
            if images.is_empty() {
                if text.is_empty() {
                    return None;
                }
                return Some(div().w_full().text_color(rgb(colors.muted)).child(text).into_any_element());
            }
            let mut i = Inline {
                base: cx.base.clone(),
                images,
                align: html_align(&h.value),
                ..Inline::default()
            };
            i.push(&text, &Style::default());
            i.element(cx)
        }
        Node::Root(r) => col().w_full().gap(px(10.)).children(blocks(&r.children, cx)).into_any_element(),
        Node::Definition(_) | Node::FootnoteDefinition(_) | Node::Yaml(_) | Node::Toml(_) => return None,
        other => {
            let children = other.children()?;
            div().w_full().child(inline(children, cx)).into_any_element()
        }
    })
}

/// Render Markdown text. Unparsable input falls back to plain text.
#[allow(clippy::too_many_arguments)]
pub fn render(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
) -> AnyElement {
    render_with(id, text, breaks, colors, mono, mono_size, select, on_link, None, None).0
}

/// Render a Markdown file as a page: source newlines are spaces, and relative
/// image paths resolve against `dir`.
#[allow(dead_code)]
pub fn render_file(
    id: SharedString,
    text: &str,
    dir: &std::path::Path,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
) -> AnyElement {
    let base = Some(Rc::from(dir));
    render_with(id, text, Breaks::Soft, colors, mono, mono_size, None, None, None, base).0
}

/// Render the revealed part of a streaming reply, fading its words in by
/// `fade`. Also returns how many words were drawn, for the next frame.
#[allow(clippy::too_many_arguments)]
pub fn render_revealing(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
    fade: super::reveal::Fade,
) -> (AnyElement, usize) {
    render_with(id, text, breaks, colors, mono, mono_size, select, on_link, Some(fade), None)
}

#[allow(clippy::too_many_arguments)]
fn render_with(
    id: SharedString,
    text: &str,
    breaks: Breaks,
    colors: Palette,
    mono: SharedString,
    mono_size: Pixels,
    select: Option<(super::select::Shared, usize)>,
    on_link: Option<OnLink>,
    fade: Option<super::reveal::Fade>,
    base: Option<Rc<std::path::Path>>,
) -> (AnyElement, usize) {
    super::syntax::set_dark(colors.dark);
    let open_fence_end = ends_in_open_fence(text).then(|| bracket_spaced_paths(text).len());
    let cx = Ctx {
        id,
        next: Cell::new(0),
        colors,
        mono,
        mono_size,
        breaks,
        select,
        segment: Cell::new(0),
        on_link,
        fade,
        word: Cell::new(0),
        open_fence_end,
        base,
    };
    let element = render_ast(&cx, text);
    (element, cx.word.get())
}

/// Split streaming/long Markdown at the last blank-line boundary outside any
/// fenced code block so completed blocks hit `PARSE_CACHE` in O(1) while only
/// the trailing active block re-parses on each streaming tick.
fn split_completed_markdown_prefix(text: &str) -> Option<(&str, &str)> {
    if text.len() < 1024 {
        return None;
    }
    // Reference-style link definitions (`[label]: url`) can span across blocks.
    let mut fence: Option<(char, usize)> = None;
    let mut last_split: Option<usize> = None;
    let mut prev_blank = false;
    let mut offset = 0usize;

    for raw_line in text.split_inclusive('\n') {
        let line = raw_line.trim_end_matches(['\r', '\n']);
        let trimmed = line.trim_start();
        let was_outside_fence = fence.is_none();
        if was_outside_fence && trimmed.starts_with('[') && trimmed.contains("]:") {
            return None;
        }
        let is_blank = trimmed.is_empty();
        if was_outside_fence && prev_blank && !is_blank {
            last_split = Some(offset);
        }
        let mut chars = trimmed.chars();
        let first = chars.next();
        if let Some(ch @ ('`' | '~')) = first {
            let count = 1 + chars.take_while(|&c| c == ch).count();
            if count >= 3 {
                match fence {
                    None => fence = Some((ch, count)),
                    Some((open_ch, open_len))
                        if open_ch == ch && count >= open_len && trimmed[count..].trim().is_empty() =>
                    {
                        fence = None;
                    }
                    _ => {}
                }
            }
        }
        prev_blank = fence.is_none() && is_blank;
        offset += raw_line.len();
    }

    let split_at = last_split?;
    let prefix = text[..split_at].trim_end_matches(['\r', '\n']);
    let tail = &text[split_at..];
    (!prefix.is_empty() && !tail.trim().is_empty()).then_some((prefix, tail))
}

fn render_ast(cx: &Ctx, text: &str) -> AnyElement {
    if cx.fade.is_some()
        && let Some((prefix, tail)) = split_completed_markdown_prefix(text)
        && let (Ok(prefix_ast), Ok(tail_ast)) =
            (parsed_markdown_by_text(prefix), parsed_markdown(&cx.id, tail))
        && let (Node::Root(p_root), Node::Root(t_root)) = (prefix_ast.as_ref(), tail_ast.as_ref())
    {
        let mut rendered = blocks(&p_root.children, cx);
        rendered.extend(blocks(&t_root.children, cx));
        return col()
            .w_full()
            .gap(px(10.))
            .text_size(px(crate::theme::ui_size()))
            .children(rendered)
            .into_any_element();
    }

    match parsed_markdown(&cx.id, text) {
        Ok(ast) => match ast.as_ref() {
            Node::Root(root) => col()
                .w_full()
                .gap(px(10.))
                .text_size(px(crate::theme::ui_size()))
                .children(blocks(&root.children, cx))
                .into_any_element(),
            _ => div()
                .text_size(px(crate::theme::ui_size()))
                .child(text.to_string())
                .into_any_element(),
        },
        Err(()) => div()
            .text_size(px(crate::theme::ui_size()))
            .child(text.to_string())
            .into_any_element(),
    }
}

/// The text segments `render` registers as selectable, without creating any
/// layouts. Virtual transcript rows use this to keep find and copy complete
/// before a row has ever been mounted.
pub fn logical_segments(text: &str, breaks: Breaks) -> Vec<SharedString> {
    let Ok(ast) = parsed_markdown_by_text(text) else {
        return vec![text.to_string().into()];
    };

    let mut segments = Vec::new();
    match ast.as_ref() {
        Node::Root(root) => collect_block_segments(&root.children, breaks, &mut segments),
        node => collect_one_block_segment(node, breaks, &mut segments),
    }
    segments
}

fn collect_inline_segment(
    nodes: &[Node],
    style: &Style,
    breaks: Breaks,
    segments: &mut Vec<SharedString>,
) {
    let mut inline = Inline::default();
    inline.walk(nodes, style, breaks);

    // `Inline::element` omits its text child when an image is the sole inline
    // content, so do the same rather than creating a key the renderer lacks.
    if inline.images.is_empty() || !inline.text.trim().is_empty() {
        segments.push(inline.text.into());
    }
}

fn collect_block_segments(nodes: &[Node], breaks: Breaks, segments: &mut Vec<SharedString>) {
    for node in nodes {
        collect_one_block_segment(node, breaks, segments);
    }
}

fn collect_one_block_segment(node: &Node, breaks: Breaks, segments: &mut Vec<SharedString>) {
    match node {
        Node::Paragraph(paragraph) => {
            collect_inline_segment(&paragraph.children, &Style::default(), breaks, segments)
        }
        Node::Heading(heading) => {
            collect_inline_segment(&heading.children, &Style::default(), breaks, segments)
        }
        Node::List(list) => {
            for item in &list.children {
                if let Node::ListItem(item) = item {
                    collect_block_segments(&item.children, breaks, segments);
                }
            }
        }
        Node::Code(code) => segments.extend(super::syntax::lines(&code.value)),
        Node::Blockquote(quote) => collect_block_segments(&quote.children, breaks, segments),
        Node::Table(table) => {
            for (row_index, row) in table.children.iter().enumerate() {
                let Node::TableRow(row) = row else { continue };
                let style = Style {
                    bold: row_index == 0,
                    ..Style::default()
                };
                for cell in &row.children {
                    if let Node::TableCell(cell) = cell {
                        collect_inline_segment(&cell.children, &style, breaks, segments);
                    }
                }
            }
        }
        Node::Html(_)
        | Node::ThematicBreak(_)
        | Node::Definition(_)
        | Node::FootnoteDefinition(_)
        | Node::Yaml(_)
        | Node::Toml(_) => {}
        Node::Root(root) => collect_block_segments(&root.children, breaks, segments),
        other => {
            if let Some(children) = other.children() {
                collect_inline_segment(children, &Style::default(), breaks, segments);
            }
        }
    }
}

/// The Markdown targets and plain-text paths a transcript message refers to.
pub(super) fn mentioned_paths(text: &str) -> Vec<String> {
    fn visit(node: &Node, paths: &mut Vec<String>) {
        let value = match node {
            Node::Text(text) => Some(&text.value),
            Node::InlineCode(code) => {
                if let Some(path) = spaced_path(&code.value) {
                    paths.push(path.to_string());
                    None
                } else {
                    Some(&code.value)
                }
            }
            Node::Image(image) => {
                paths.push(image.url.clone());
                None
            }
            Node::Link(link) if link.url.starts_with("chip:") => {
                if let Some((_, sent)) = link.url.split_once('|') {
                    paths.push(sent.trim_start_matches('@').to_string());
                }
                return;
            }
            Node::Link(link) => {
                paths.push(link.url.clone());
                None
            }
            _ => None,
        };

        if let Some(value) = value {
            paths.extend(
                path_spans(value)
                    .into_iter()
                    .map(|span| value[span].to_string()),
            );
        }
        if let Some(children) = node.children() {
            for child in children {
                visit(child, paths);
            }
        }
    }

    let Ok(root) = parse_markdown(text) else {
        return Vec::new();
    };
    let mut paths = Vec::new();
    visit(&root, &mut paths);

    let mut seen = std::collections::HashSet::new();
    paths.retain(|path| seen.insert(path.clone()));
    paths
}

/// Where `s` names files or folders in plain text: `src/x.rs`, `src/x.rs:12`,
/// `./out/a.webm`, `/Users/me/notes`, `~/Downloads/a.png`. Relative paths need
/// a folder and an extension, so prose like "and/or" stays text.
fn path_spans(s: &str) -> Vec<Range<usize>> {
    let mut spans = Vec::new();
    let mut start = None;
    for (i, ch) in s.char_indices().chain(std::iter::once((s.len(), ' '))) {
        match (ch.is_whitespace(), start) {
            (false, None) => start = Some(i),
            (true, Some(from)) => {
                start = None;
                let word = &s[from..i];
                let lead = word.len() - word.trim_start_matches(['(', '[', '<', '"', '\'', '`']).len();
                let word = word[lead..].trim_end_matches([')', ']', '>', '"', '\'', '`', '.', ',', ';', ':', '!', '?']);
                if is_path(word) {
                    spans.push(from + lead..from + lead + word.len());
                }
            }
            _ => {}
        }
    }
    spans
}

/// A code span holding one existing absolute or `~/` path containing spaces,
/// e.g. `/Users/me/Library/Application Support/x.jpg`.
fn spaced_path(code: &str) -> Option<&str> {
    let path = code.trim();
    let spaced = path.contains(' ') && !path.contains(['\n', '\t']) && !path.contains("  ");
    if !spaced || !(path.starts_with('/') || path.starts_with("~/")) || !is_path(&path.replace(' ', "_")) {
        return None;
    }
    let file = match path.strip_prefix("~/") {
        Some(rest) => std::env::home_dir()?.join(rest),
        None => std::path::PathBuf::from(path),
    };
    file.exists().then_some(path)
}

fn is_path(word: &str) -> bool {
    if word.contains("://") || !word.contains('/') {
        return false;
    }
    // A trailing `:12`, `:12:3` or `:12-20`.
    let mut path = word;
    for _ in 0..2 {
        match path.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit() || b == b'-') => path = head,
            _ => break,
        }
    }
    if !path.chars().all(|c| c.is_alphanumeric() || "/._-~@+".contains(c)) || path.contains("//") {
        return false;
    }
    let parts = path.split('/').filter(|p| !p.is_empty()).count();
    if path.starts_with('/') || path.starts_with("~/") {
        return parts >= 2;
    }
    let first = path.chars().next().unwrap_or(' ');
    let named = path.rsplit('/').next().and_then(|name| name.rsplit_once('.')).is_some_and(|(stem, ext)| {
        !stem.is_empty() && (1..=10).contains(&ext.len()) && ext.chars().all(|c| c.is_ascii_alphanumeric()) && ext.chars().any(|c| c.is_ascii_alphabetic())
    });
    parts >= 2 && (first.is_alphanumeric() || first == '.' || first == '_') && (named || path.starts_with("./") || path.starts_with("../"))
}

#[cfg(test)]
mod tests {
    // Not `super::*`: gpui's own `test` attribute would shadow the built-in one.
    use super::{
        Breaks, Inline, Node, PARSE_CACHE_BUCKETS, PARSE_CACHE_ENTRIES_PER_BUCKET, Style,
        clear_parse_cache, logical_segments, mentioned_paths, parse_count, parsed_markdown,
        path_spans, strip_tags,
    };

    fn run(len: usize) -> gpui::TextRun {
        gpui::TextRun {
            len,
            font: gpui::font("Helvetica"),
            color: gpui::black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }
    }

    #[test]
    fn fades_only_the_trailing_words_and_counts_every_word() {
        use super::super::reveal::Fade;
        let text = "one two three four";
        // Words 0..2 settled, 2 halfway, 3 not yet reported.
        let fade = Fade::new(3, vec![(2..3, 0.5)]);
        let word = std::cell::Cell::new(0);
        let runs = super::fade_runs(text, vec![run(4), run(14)], &fade, &word);
        assert_eq!(word.get(), 4);
        assert_eq!(runs.iter().map(|r| r.len).sum::<usize>(), text.len());
        // First two words stay fully opaque; trailing word sweeps left-to-right; unreported word is 0.
        assert_eq!((runs[0].len, runs[0].color.a), (4, 1.));
        assert_eq!((runs[1].len, runs[1].color.a), (4, 1.));
        let mid_alphas: Vec<f32> = runs[2..7].iter().map(|r| r.color.a).collect();
        assert!(
            mid_alphas.windows(2).all(|w| w[0] > w[1]),
            "soft-mask reveal should sweep left-to-right: {mid_alphas:?}"
        );
        assert_eq!((runs.last().unwrap().len, runs.last().unwrap().color.a), (4, 0.));
        // Settled text keeps its runs untouched; the count carries across blocks.
        let runs = super::fade_runs("five six", vec![run(8)], &Fade::new(9, vec![]), &word);
        assert_eq!(runs.len(), 1);
        assert_eq!(word.get(), 6);
    }

    #[test]
    fn finds_media_references_in_markdown_and_chips() {
        let text = "Recorded `out/demo.mp4` and ![shot](/tmp/a.png).\n\nSee [the clip](./clips/b.webm), and [x](<chip:file|@shots/c.png>). Twice: out/demo.mp4";
        assert_eq!(
            mentioned_paths(text),
            [
                "out/demo.mp4",
                "/tmp/a.png",
                "./clips/b.webm",
                "shots/c.png"
            ]
        );
    }
    use gpui::SharedString;
    use std::rc::Rc;

    #[test]
    fn reuses_only_the_current_source_for_a_render_id() {
        clear_parse_cache();
        let id: SharedString = "markdown-cache-test".into();
        let first = parsed_markdown(&id, "one").unwrap();
        let again = parsed_markdown(&id, "one").unwrap();
        let changed = parsed_markdown(&id, "two").unwrap();

        assert!(
            Rc::ptr_eq(&first, &again),
            "unchanged Markdown reuses its parsed tree"
        );
        assert!(
            !Rc::ptr_eq(&first, &changed),
            "same-length edits replace stale Markdown"
        );
    }

    #[test]
    fn cache_admits_a_new_thread_after_reaching_capacity() {
        clear_parse_cache();
        for n in 0..PARSE_CACHE_BUCKETS * PARSE_CACHE_ENTRIES_PER_BUCKET {
            let id: SharedString = format!("markdown-cache-overflow-{n}").into();
            parsed_markdown(&id, "reply").unwrap();
        }
        let new_thread: SharedString = "markdown-cache-new-thread".into();
        let first = parsed_markdown(&new_thread, "fresh reply").unwrap();
        let again = parsed_markdown(&new_thread, "fresh reply").unwrap();

        assert!(
            Rc::ptr_eq(&first, &again),
            "a new thread stays cacheable after earlier transcripts fill other buckets"
        );
    }

    #[test]
    fn cache_keeps_one_medium_sized_reply_warm() {
        clear_parse_cache();
        let id: SharedString = "markdown-cache-medium-reply".into();
        let reply = format!("{}\n", "word ".repeat(4_800));
        assert!(reply.len() > 16 * 1024 && reply.len() < 64 * 1024);

        let first = parsed_markdown(&id, &reply).unwrap();
        let again = parsed_markdown(&id, &reply).unwrap();

        assert!(
            Rc::ptr_eq(&first, &again),
            "a cacheable medium reply remains warm in its bucket"
        );
    }

    fn flatten(src: &str, breaks: Breaks) -> Inline {
        let Ok(Node::Root(root)) = markdown::to_mdast(src, &markdown::ParseOptions::gfm()) else {
            panic!()
        };
        let Node::Paragraph(p) = &root.children[0] else { panic!() };
        let mut i = Inline::default();
        i.walk(&p.children, &Style::default(), breaks);
        i
    }
    #[test]
    fn local_images_leave_the_text() {
        let i = flatten("See ![chart](/tmp/chart.png) and ![remote](https://x.dev/a.png) and ![v](/tmp/a.mp4)", Breaks::Soft);
        assert_eq!(
            i.images,
            [(
                "/tmp/chart.png".to_string(),
                super::Picture::Local(std::path::PathBuf::from("/tmp/chart.png")),
                super::Sizing::default(),
            )]
        );
        assert_eq!(i.text, "See  and [remote] and [v]");
    }

    #[test]
    fn finds_images_beside_the_file() {
        let dir = std::env::temp_dir().join(format!("md-images-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("docs")).unwrap();
        std::fs::write(dir.join("docs/shot.png"), b"png").unwrap();
        std::fs::write(dir.join("logo.svg"), "<svg/>").unwrap();
        let find = |url: &str| super::Picture::find(url, Some(&dir));
        assert_eq!(
            find("docs/shot.png"),
            Some(super::Picture::Local(dir.join("docs/shot.png")))
        );
        assert_eq!(
            find("./docs/shot.png?raw=true"),
            Some(super::Picture::Local(dir.join("docs/shot.png")))
        );
        assert_eq!(
            find("<logo.svg>"),
            Some(super::Picture::Svg(dir.join("logo.svg")))
        );
        assert_eq!(find("missing.png"), None);
        assert_eq!(super::Picture::find("docs/shot.png", None), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reads_img_tags() {
        let html = r#"<p align="center"><img data-src="no.png" src="assets/logo.png" alt='Logo' width=200><IMG SRC=a.svg /></p>"#;
        let px = |w| super::Sizing {
            width: Some(super::Extent::Px(w)),
            height: None,
        };
        assert_eq!(
            super::html_images(html),
            vec![
                ("assets/logo.png".into(), "Logo".into(), px(200.)),
                ("a.svg".into(), String::new(), super::Sizing::default())
            ]
        );
        let half = super::html_images(r#"<img src="a.png" width="50%" height="40px">"#);
        assert_eq!(
            half[0].2,
            super::Sizing {
                width: Some(super::Extent::Part(0.5)),
                height: Some(40.)
            }
        );
        assert!(super::html_images("<details><summary>x</summary></details>").is_empty());
        assert_eq!(super::html_align(html), super::Align::Center);
        assert_eq!(
            super::html_align("<div style=\"text-align: right\">x</div>"),
            super::Align::Right
        );
        assert_eq!(super::html_align("<details>x</details>"), super::Align::Left);
    }

    #[test]
    fn spaced_targets_are_bracketed() {
        use super::bracket_spaced_paths as b;
        assert_eq!(
            b("![s](/Users/a/Library/Application Support/s.jpg)."),
            "![s](</Users/a/Library/Application Support/s.jpg>)."
        );
        assert_eq!(
            b("[x](~/My Files/a.md) and [y](./my dir/b.md)"),
            "[x](<~/My Files/a.md>) and [y](<./my dir/b.md>)"
        );
        for same in [
            "![s](</a b/s.jpg>)",
            "[w](https://x.dev/a b)",
            "[t](/a.png \"a title\")",
            "```\n![s](/a b/s.jpg)\n```\n",
            "no links here",
        ] {
            assert_eq!(b(same), same);
        }
        assert_eq!(
            b("```md\n[x](/a b)\n```\n[x](/a b)"),
            "```md\n[x](/a b)\n```\n[x](</a b>)"
        );
    }

    #[test]
    fn spaced_paths_in_code() {
        let dir = std::env::temp_dir().join("md spaced path");
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("stitched.jpg");
        std::fs::write(&file, b"").unwrap();
        let p = file.to_string_lossy().into_owned();
        assert_eq!(super::spaced_path(&p), Some(p.as_str()));
        assert_eq!(super::spaced_path(&format!(" {p} ")), Some(p.as_str()));
        assert_eq!(super::spaced_path("/no such/place.jpg"), None);
        assert_eq!(super::spaced_path("git add src/a.rs"), None);
        assert_eq!(super::spaced_path("/usr/bin/env node"), None);
        assert_eq!(mentioned_paths(&format!("saved at `{p}`.")), vec![p.clone()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn detects_open_fences() {
        assert!(!super::ends_in_open_fence("plain"));
        assert!(super::ends_in_open_fence("```mermaid\nflowchart TD\n  A --> B"));
        assert!(!super::ends_in_open_fence("```mermaid\nflowchart TD\n  A --> B\n```"));
        assert!(super::ends_in_open_fence("~~~mermaid\ngraph LR"));
        assert!(!super::ends_in_open_fence("~~~mermaid\ngraph LR\n~~~"));
    }

    #[test]
    fn styles_inline_code_and_links() {
        let i = flatten("Run `cargo test` or see [the docs](https://x.dev) now", Breaks::Soft);
        assert_eq!(i.text, "Run cargo test or see the docs now");
        assert!(i.runs.iter().any(|(len, s)| s.code && *len == "cargo test".len()));
        assert_eq!(i.links, vec![(22..30, "https://x.dev".to_string())]);
    }
    #[test]
    fn chip_links_become_chips() {
        let i = flatten("see [my file.rs](<chip:app-icons/file-code.svg|@src/my file.rs>) now", Breaks::Hard);
        assert_eq!(i.chips.len(), 1);
        assert_eq!(i.chips[0].1.as_ref(), "app-icons/file-code.svg");
        assert!(i.text[i.chips[0].0.clone()].contains("my\u{a0}file.rs"));
        assert!(i.links.is_empty() && i.text.starts_with("see ") && i.text.ends_with(" now"));
    }
    #[test]
    fn finds_paths_in_text() {
        let found = |s: &str| path_spans(s).into_iter().map(|r| s[r].to_string()).collect::<Vec<_>>();
        assert_eq!(found("Video: output/review-recordings/eng-1165/scan-to-admit.webm (about 35s)."), ["output/review-recordings/eng-1165/scan-to-admit.webm"]);
        assert_eq!(found("see (src/x.rs:12), ~/Downloads/a.png and /Users/me/notes."), ["src/x.rs:12", "~/Downloads/a.png", "/Users/me/notes"]);
        assert_eq!(found("and/or, km/h, 1.2/3.4, https://x.dev/a.rs, Cargo.toml, /"), Vec::<String>::new());
    }

    #[test]
    fn logical_segments_follow_rendered_selectable_order() {
        let segments = logical_segments(
            "heading\n=======\n\nA **paragraph**.\n\n```rs\nlet x = 1;\nlet y = 2;\n```\n\n| left | right |\n| --- | --- |\n| one | two |",
            Breaks::Hard,
        );

        assert_eq!(
            segments
                .iter()
                .map(AsRef::<str>::as_ref)
                .collect::<Vec<_>>(),
            [
                "heading",
                "A paragraph.",
                "let x = 1;",
                "let y = 2;",
                "left",
                "right",
                "one",
                "two"
            ],
        );
    }
    #[test]
    fn links_paths_only_when_asked() {
        let Ok(Node::Root(root)) = markdown::to_mdast("open `src/a.rs` or src/b.rs now", &markdown::ParseOptions::gfm()) else { panic!() };
        let Node::Paragraph(p) = &root.children[0] else { panic!() };
        let mut i = Inline { autolink: true, ..Inline::default() };
        i.walk(&p.children, &Style::default(), Breaks::Soft);
        assert_eq!(i.links.iter().map(|(_, u)| u.as_str()).collect::<Vec<_>>(), ["src/a.rs", "src/b.rs"]);
        assert_eq!(i.file_badges.len(), 2);
        assert!(i.text.contains("a.rs") && i.text.contains("b.rs"));
        assert!(!i.text.contains("src/a.rs"));
        assert!(flatten("open src/b.rs now", Breaks::Soft).links.is_empty());
    }

    #[test]
    fn markdown_file_links_become_file_badges() {
        let i = flatten(
            "Edited [agent.rs](file:///repo/src/agent.rs) and [src/settings.rs](src/settings.rs) plus [docs](https://example.com).",
            Breaks::Soft,
        );
        assert_eq!(i.file_badges.len(), 2);
        assert_eq!(i.links.len(), 3);
        assert!(i.text[i.file_badges[0].0.clone()].ends_with("agent.rs"));
        assert!(i.text[i.file_badges[1].0.clone()].ends_with("settings.rs"));
        assert_eq!(i.file_badges[0].2, super::super::file_kind::Tint::Orange);
    }
    #[test]
    fn soft_and_hard_breaks() {
        assert_eq!(flatten("one\ntwo", Breaks::Soft).text, "one two");
        assert_eq!(flatten("one\ntwo", Breaks::Hard).text, "one\ntwo");
    }
    #[test]
    fn logical_segments_and_render_share_parse_cache() {
        clear_parse_cache();
        let id: SharedString = "streaming-row-1".into();
        let text = "Streaming **markdown** block\n\n```rs\nlet x = 1;\n```";

        let segments = logical_segments(text, Breaks::Hard);
        assert_eq!(parse_count(), 1);
        assert_eq!(
            segments.iter().map(AsRef::<str>::as_ref).collect::<Vec<_>>(),
            ["Streaming markdown block", "let x = 1;"]
        );

        let _ast = parsed_markdown(&id, text).unwrap();
        assert_eq!(
            parse_count(),
            1,
            "parsed_markdown should reuse the AST parsed by logical_segments"
        );
    }

    #[test]
    fn strips_html_tags() {
        assert_eq!(strip_tags("<details><summary>More</summary> info</details>"), "More info");
    }

    #[test]
    fn incremental_markdown_split_preserves_fences_and_skips_ref_links() {
        let intro = format!(
            "Intro paragraph {}\n\n```rust\nfn main() {{}}\n```\n\n",
            "word ".repeat(220)
        );
        let growing = format!("{intro}Streaming tail paragraph");
        let (prefix, tail) = super::split_completed_markdown_prefix(&growing)
            .expect("should split before streaming tail");
        assert!(prefix.ends_with("```"));
        assert_eq!(tail, "Streaming tail paragraph");

        // Unclosed code fence must not split inside the fence.
        let unclosed = format!(
            "Intro {}\n\n```rust\nlet x = 1;\n\nlet y = 2;",
            "word ".repeat(220)
        );
        let (prefix2, tail2) = super::split_completed_markdown_prefix(&unclosed)
            .expect("should split before the unclosed fence, not inside it");
        assert!(!tail2.starts_with("let y"));
        assert!(!prefix2.contains("let x = 1;"));

        // Reference-style link definitions disable splitting so link resolution stays intact.
        let with_ref = format!(
            "{}\n\n[doc]: https://example.com\n\nSee [doc].",
            "word ".repeat(220)
        );
        assert!(super::split_completed_markdown_prefix(&with_ref).is_none());
    }
}
