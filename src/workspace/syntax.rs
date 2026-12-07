//! Tree-sitter syntax highlighting (GPUI Component's grammars, as in Zed), in
//! Atom's One Light and One Dark. Carried over from Gitflow. Styles are split
//! per line so virtualized views can colour only what they draw, and both
//! themes are computed, so switching appearance is free.
use gpui::{HighlightStyle, SharedString};
use gpui_component::{
    Rope,
    highlighter::{HighlightTheme, SyntaxHighlighter},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, VecDeque},
    hash::{DefaultHasher, Hash, Hasher},
    ops::Range,
    rc::Rc,
    sync::LazyLock,
};

/// Larger files show as plain text; highlighting them would stall the view.
const MAX_BYTES: usize = 1_500_000;
const MAX_LINES: usize = 40_000;

pub type LineStyles = Vec<(Range<usize>, HighlightStyle)>;
pub struct Highlights {
    pub light: Vec<LineStyles>,
    pub dark: Vec<LineStyles>,
}
impl Highlights {
    pub fn line(&self, dark: bool, n: usize) -> Option<&LineStyles> {
        if dark { self.dark.get(n) } else { self.light.get(n) }
    }
}

/// The grammar for a file name or a fenced code block's tag, if one is bundled.
pub fn language(name: &str) -> Option<&'static str> {
    let lower = name.to_ascii_lowercase();
    let file = lower.rsplit('/').next().unwrap_or(&lower);
    match file {
        "makefile" | "gnumakefile" => return Some("make"),
        "cmakelists.txt" => return Some("cmake"),
        _ => {}
    }
    let ext = file.rsplit_once('.').map(|(_, e)| e).unwrap_or(file);
    Some(match ext {
        "rs" | "rust" => "rust",
        "ts" | "mts" | "cts" | "typescript" => "typescript",
        // The bundled TSX grammar carries only TypeScript's own highlight query (no
        // strings, keywords or JSX); JavaScript's reads TSX far better.
        "tsx" => "javascript",
        "js" | "mjs" | "cjs" | "jsx" | "javascript" => "javascript",
        "py" | "pyi" | "python" => "python",
        "go" | "golang" => "go",
        "rb" | "ruby" | "rake" | "gemspec" => "ruby",
        "java" => "java",
        "c" | "h" => "c",
        "cc" | "cpp" | "cxx" | "hpp" | "hh" | "hxx" | "c++" => "cpp",
        "cs" | "csharp" => "csharp",
        "css" | "scss" => "css",
        "html" | "htm" => "html",
        "json" | "jsonc" | "json5" => "json",
        "yaml" | "yml" => "yaml",
        "toml" => "toml",
        "md" | "markdown" | "mdx" => "markdown",
        "sh" | "bash" | "zsh" | "shell" | "console" => "bash",
        "sql" => "sql",
        "swift" => "swift",
        "zig" => "zig",
        "ex" | "exs" | "elixir" => "elixir",
        "graphql" | "gql" => "graphql",
        "proto" | "protobuf" => "proto",
        "scala" | "sc" => "scala",
        "diff" | "patch" => "diff",
        "erb" => "erb",
        "ejs" => "ejs",
        "make" | "mk" => "make",
        "cmake" => "cmake",
        _ => return None,
    })
}

/// Highlight `lines` (already tab-expanded) as `lang`, for both themes.
pub fn highlight(lang: &str, lines: &[SharedString]) -> Option<Highlights> {
    highlight_with_themes(lang, lines, true, true)
}

/// Highlight `lines` (already tab-expanded) as `lang`, for only the active theme.
fn highlight_theme(lang: &str, lines: &[SharedString], dark: bool) -> Option<Highlights> {
    highlight_with_themes(lang, lines, !dark, dark)
}

fn highlight_with_themes(
    lang: &str,
    lines: &[SharedString],
    want_light: bool,
    want_dark: bool,
) -> Option<Highlights> {
    if lines.len() > MAX_LINES {
        return None;
    }
    let mut text = String::new();
    let mut starts = Vec::with_capacity(lines.len());
    for l in lines {
        starts.push(text.len());
        text.push_str(l);
        text.push('\n');
    }
    if text.len() > MAX_BYTES {
        return None;
    }
    let mut highlighter = SyntaxHighlighter::new(lang);
    highlighter.update(None, &Rope::from_str(&text));
    let whole = 0..text.len();
    let split = |theme: &HighlightTheme| per_line(&highlighter.styles(&whole, theme), &starts, lines);
    Some(Highlights {
        light: if want_light { split(&ONE_LIGHT) } else { Vec::new() },
        dark: if want_dark { split(&ONE_DARK) } else { Vec::new() },
    })
}

pub const DEFAULT_TAB_WIDTH: usize = 4;

thread_local! {
    /// How code is indented on screen: columns per tab stop, and whether indent
    /// guides are drawn. Kept here, like the fonts, because views read them deep
    /// inside list closures; everything that draws runs on the one UI thread.
    static INDENTATION: Cell<(usize, bool)> = const { Cell::new((DEFAULT_TAB_WIDTH, true)) };
    /// Active appearance for `cached` so Tree-sitter only styles the visible theme.
    static DARK_MODE: Cell<bool> = const { Cell::new(true) };
}

/// Set whether the active UI theme is dark.
pub fn set_dark(dark: bool) {
    DARK_MODE.set(dark);
}
pub fn is_dark() -> bool {
    DARK_MODE.get()
}

/// Set the tab width (clamped to 1–8) and whether indent guides show.
pub fn set_indentation(tab_width: usize, guides: bool) {
    INDENTATION.set((tab_width.clamp(1, 8), guides));
}
pub fn tab_width() -> usize {
    INDENTATION.get().0
}
pub fn show_guides() -> bool {
    INDENTATION.get().1
}

/// A line with its tabs expanded to spaces, up to the next tab stop (a tab has
/// no width of its own in a text run).
pub fn expand_tabs(line: &str) -> String {
    expand_tabs_to(line, tab_width())
}

fn expand_tabs_to(line: &str, width: usize) -> String {
    if !line.contains('\t') {
        return line.to_string();
    }
    let mut out = String::with_capacity(line.len() + width * 2);
    let mut column = 0;
    for c in line.chars() {
        if c == '\t' {
            let pad = width - column % width;
            out.extend(std::iter::repeat_n(' ', pad));
            column += pad;
        } else {
            out.push(c);
            column += 1;
        }
    }
    out
}

/// The part of `line` that bytes `from..to` of its expanded form (as
/// `expand_tabs` draws it) show. A tab is taken when any of its spaces are.
pub fn source_span(line: &str, from: usize, to: usize) -> &str {
    source_span_to(line, from, to, tab_width())
}

fn source_span_to(line: &str, from: usize, to: usize, width: usize) -> &str {
    if !line.contains('\t') {
        return line.get(from.min(line.len())..to.min(line.len()).max(from.min(line.len()))).unwrap_or_default();
    }
    // Walk the line, tracking where each character starts and ends when expanded.
    let (mut start, mut end) = (line.len(), line.len());
    let (mut shown, mut column) = (0, 0);
    for (i, c) in line.char_indices() {
        let size = if c == '\t' { width - column % width } else { c.len_utf8() };
        column += if c == '\t' { size } else { 1 };
        let next = shown + size;
        if start == line.len() && next > from {
            start = i;
        }
        if next > to && end == line.len() {
            end = if shown < to && c == '\t' { i + 1 } else { i };
        }
        shown = next;
    }
    line.get(start..end.max(start)).unwrap_or_default()
}

/// A text as the lines views draw: no line endings, tabs expanded.
pub fn lines(text: &str) -> Vec<SharedString> {
    text.lines().map(|l| expand_tabs(l).into()).collect()
}

/// Where vertical indent guides fall in a run of lines (as `lines` makes them):
/// the indent step in columns, and how many guides each line carries. A guide
/// sits at every step left of a line's text; a blank line takes the lesser of
/// the lines around it, so guides run unbroken through gaps in a block.
pub fn indent_guides<S: AsRef<str>>(lines: &[S]) -> (usize, Vec<u16>) {
    let indents: Vec<Option<usize>> = lines
        .iter()
        .map(|l| {
            let l = l.as_ref();
            let text = l.trim_start_matches(' ');
            (!text.trim().is_empty()).then(|| l.len() - text.len())
        })
        .collect();
    // The step is the commonest rise from one non-blank line to the next.
    let mut rises = [0usize; 9];
    let mut last = 0;
    for &n in indents.iter().flatten() {
        if n > last && n - last <= 8 && n - last >= 2 {
            rises[n - last] += 1;
        }
        last = n;
    }
    let unit = (2..=8).max_by_key(|&s| (rises[s], s == 4)).filter(|&s| rises[s] > 0).unwrap_or(4);
    let levels = |n: usize| n.div_ceil(unit) as u16;
    let mut out = vec![0; lines.len()];
    let mut below = 0;
    for (i, indent) in indents.iter().enumerate().rev() {
        if let Some(n) = indent {
            below = levels(*n);
        }
        out[i] = below;
    }
    let mut above = 0;
    for (i, indent) in indents.iter().enumerate() {
        match indent {
            Some(_) => above = out[i],
            None => out[i] = out[i].min(above),
        }
    }
    (unit, out)
}

/// How many highlighted texts to keep in the bounded LRU cache.
const CACHE: usize = 256;

#[derive(Default)]
struct SyntaxCache {
    map: HashMap<u64, Option<Rc<Highlights>>>,
    order: VecDeque<u64>,
}

impl SyntaxCache {
    fn get(&mut self, key: u64) -> Option<Option<Rc<Highlights>>> {
        let hit = self.map.get(&key)?.clone();
        if let Some(pos) = self.order.iter().position(|&k| k == key) {
            self.order.remove(pos);
            self.order.push_back(key);
        }
        Some(hit)
    }

    fn insert(&mut self, key: u64, value: Option<Rc<Highlights>>) {
        if self.map.contains_key(&key) {
            self.map.insert(key, value);
            if let Some(pos) = self.order.iter().position(|&k| k == key) {
                self.order.remove(pos);
                self.order.push_back(key);
            }
            return;
        }
        while self.map.len() >= CACHE {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            self.map.remove(&oldest);
        }
        self.order.push_back(key);
        self.map.insert(key, value);
    }

    #[cfg(test)]
    fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.map.len()
    }
}

thread_local! {
    static SEEN: RefCell<SyntaxCache> = RefCell::default();
}

/// Highlight a whole text by its `lines`, remembering the result for the active
/// theme. Views are rebuilt on every frame, and a code block or a diff side
/// must not be parsed again each time. `None` when no grammar fits or the text
/// is too large.
pub fn cached(name: &str, text: &str) -> Option<Rc<Highlights>> {
    cached_for(name, text, is_dark())
}

/// Highlight a whole text for a specific theme (`dark` vs `light`), using the
/// bounded LRU cache.
pub fn cached_for(name: &str, text: &str, dark: bool) -> Option<Rc<Highlights>> {
    let lang = language(name)?;
    let mut hasher = DefaultHasher::new();
    // Ranges index the tab-expanded lines, so the width and theme are part of the key.
    (lang, tab_width(), dark, text).hash(&mut hasher);
    let key = hasher.finish();
    SEEN.with_borrow_mut(|seen| {
        if let Some(hit) = seen.get(key) {
            return hit;
        }
        let made = highlight_theme(lang, &lines(text), dark).map(Rc::new);
        seen.insert(key, made.clone());
        made
    })
}

/// Code colours: Atom's One Dark and One Light, in plain weights.
static ONE_DARK: LazyLock<HighlightTheme> = LazyLock::new(|| {
    one(
        "dark",
        Ui {
            fg: "#abb2bf",
            comment: "#5c6370",
            red: "#e06c75",
            orange: "#d19a66",
            yellow: "#e5c07b",
            green: "#98c379",
            cyan: "#56b6c2",
            blue: "#61afef",
            purple: "#c678dd",
        },
    )
});
static ONE_LIGHT: LazyLock<HighlightTheme> = LazyLock::new(|| {
    one(
        "light",
        Ui {
            fg: "#383a42",
            comment: "#a0a1a7",
            red: "#e45649",
            orange: "#986801",
            yellow: "#c18401",
            green: "#50a14f",
            cyan: "#0184bc",
            blue: "#4078f2",
            purple: "#a626a4",
        },
    )
});

struct Ui {
    fg: &'static str,
    comment: &'static str,
    red: &'static str,
    orange: &'static str,
    yellow: &'static str,
    green: &'static str,
    cyan: &'static str,
    blue: &'static str,
    purple: &'static str,
}
fn one(appearance: &str, c: Ui) -> HighlightTheme {
    let color = |hex: &str| serde_json::json!({ "color": hex });
    let syntax = serde_json::json!({
        "attribute": color(c.orange),
        "boolean": color(c.orange),
        "comment": color(c.comment),
        "comment.doc": color(c.comment),
        "constant": color(c.orange),
        "constructor": color(c.yellow),
        "embedded": color(c.fg),
        "enum": color(c.yellow),
        "function": color(c.blue),
        "keyword": color(c.purple),
        "label": color(c.blue),
        "link_text": color(c.blue),
        "link_uri": color(c.cyan),
        "number": color(c.orange),
        "operator": color(c.cyan),
        "preproc": color(c.purple),
        "property": color(c.red),
        "punctuation": color(c.fg),
        "punctuation.bracket": color(c.fg),
        "punctuation.delimiter": color(c.fg),
        "punctuation.list_marker": color(c.red),
        "punctuation.special": color(c.purple),
        "string": color(c.green),
        "string.escape": color(c.cyan),
        "string.regex": color(c.cyan),
        "string.special": color(c.cyan),
        "string.special.symbol": color(c.cyan),
        "tag": color(c.red),
        "tag.doctype": color(c.purple),
        "text.literal": color(c.green),
        "title": color(c.red),
        "type": color(c.yellow),
        "variable": color(c.fg),
        "variable.special": color(c.red),
        "variant": color(c.blue),
    });
    serde_json::from_value(serde_json::json!({
        "name": format!("One {appearance}"),
        "appearance": appearance,
        "style": { "editor.foreground": c.fg, "syntax": syntax },
    }))
    .expect("One theme")
}

/// Clip whole-text styles to each line, as line-relative ranges.
fn per_line(styles: &[(Range<usize>, HighlightStyle)], starts: &[usize], lines: &[SharedString]) -> Vec<LineStyles> {
    let mut out = vec![LineStyles::new(); lines.len()];
    for (range, style) in styles {
        if *style == HighlightStyle::default() || range.is_empty() {
            continue;
        }
        let mut line = starts.partition_point(|s| *s <= range.start).saturating_sub(1);
        while line < lines.len() {
            let (start, len) = (starts[line], lines[line].len());
            if start >= range.end {
                break;
            }
            let from = range.start.max(start) - start;
            let to = range.end.min(start + len) - start;
            if from < to {
                out[line].push((from..to, *style));
            }
            line += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::{
        CACHE, SEEN, cached, cached_for, expand_tabs_to, highlight, indent_guides, language, lines,
    };
    use gpui::SharedString;
    use std::rc::Rc;
    #[test]
    fn picks_languages_by_name() {
        assert_eq!(language("src/main.rs"), Some("rust"));
        assert_eq!(language("App.TSX"), Some("javascript"));
        assert_eq!(language("Makefile"), Some("make"));
        assert_eq!(language("py"), Some("python"));
        assert_eq!(language("notes.txt"), None);
    }
    #[test]
    fn styles_stay_within_their_lines() {
        let lines = ["fn main() {", "    let x = \"hi\";", "}"].map(SharedString::from);
        let h = highlight("rust", &lines).expect("rust grammar");
        assert_eq!(h.dark.len(), 3);
        assert!(h.dark[0].iter().any(|(r, _)| &lines[0][r.clone()] == "fn"));
        for (n, styles) in h.light.iter().enumerate() {
            assert!(styles.iter().all(|(r, _)| r.end <= lines[n].len()));
        }
    }
    #[test]
    fn caches_by_language_and_text() {
        let text = "fn main() {\n\tlet x = 1;\n}\n";
        let first = cached("rust", text).expect("rust grammar");
        assert!(std::rc::Rc::ptr_eq(&first, &cached("a/b.rs", text).unwrap()));
        assert_eq!(first.dark.len(), lines(text).len());
        assert_eq!(lines(text)[1], "    let x = 1;");
        assert!(cached("txt", text).is_none());
    }

    #[test]
    fn indent_guides_follow_the_step_and_bridge_blank_lines() {
        let src = ["fn a() {", "  if x {", "    y();", "", "    z();", "  }", "", "}"];
        let (unit, levels) = indent_guides(&src);
        assert_eq!(unit, 2);
        assert_eq!(levels, [0, 1, 2, 2, 2, 1, 0, 0]);
        assert_eq!(indent_guides(&["a", "    b"]).0, 4);
        assert_eq!(indent_guides::<&str>(&[]).1, Vec::<u16>::new());
    }

    #[test]
    fn tabs_expand_to_the_next_stop() {
        assert_eq!(expand_tabs_to("\tx", 4), "    x");
        assert_eq!(expand_tabs_to("ab\tc", 4), "ab  c");
        assert_eq!(expand_tabs_to("\t\tx", 2), "    x");
        assert_eq!(expand_tabs_to("abcd\te", 4), "abcd    e");
        assert_eq!(expand_tabs_to("no tabs", 8), "no tabs");
        assert_eq!(super::source_span_to("\tlet x", 0, 9, 4), "\tlet x");
        assert_eq!(super::source_span_to("\tlet x", 4, 7, 4), "let");
        assert_eq!(super::source_span_to("a\tb", 0, 2, 4), "a\t");
        assert_eq!(super::source_span_to("café", 0, 5, 4), "café");
    }

    #[test]
    fn highlights_only_the_active_theme() {
        SEEN.with_borrow_mut(|s| s.clear());
        let text = "fn main() {\n    let x = 1;\n}\n";
        let dark = cached_for("rust", text, true).expect("rust grammar");
        assert_eq!(dark.dark.len(), 3);
        assert!(dark.light.is_empty(), "light theme should not be computed when dark is active");

        let light = cached_for("rust", text, false).expect("rust grammar");
        assert_eq!(light.light.len(), 3);
        assert!(light.dark.is_empty(), "dark theme should not be computed when light is active");
    }

    #[test]
    fn lru_evicts_oldest_without_clearing_cache() {
        SEEN.with_borrow_mut(|s| s.clear());
        let first_src = "let x0 = 0;";
        let second_src = "let x1 = 1;";
        let first = cached_for("rust", first_src, true).unwrap();
        let second = cached_for("rust", second_src, true).unwrap();

        for i in 2..CACHE {
            let src = format!("let x{i} = {i};");
            cached_for("rust", &src, true).unwrap();
        }
        assert_eq!(SEEN.with_borrow(|s| s.len()), CACHE);

        // Touch `first` so it becomes MRU and `second` becomes LRU.
        let first_again = cached_for("rust", first_src, true).unwrap();
        assert!(Rc::ptr_eq(&first, &first_again));

        // Inserting one more entry must evict only `second`, keeping `CACHE` entries.
        cached_for("rust", "let extra = 999;", true).unwrap();
        assert_eq!(SEEN.with_borrow(|s| s.len()), CACHE);

        let first_after = cached_for("rust", first_src, true).unwrap();
        assert!(Rc::ptr_eq(&first, &first_after), "recently accessed entry should remain cached");

        let second_after = cached_for("rust", second_src, true).unwrap();
        assert!(!Rc::ptr_eq(&second, &second_after), "least-recently-used entry should be evicted");
    }
}
