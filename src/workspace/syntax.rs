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
        "tf" | "tfvars" | "hcl" | "terraform" | "nomad" => "hcl",
        "prisma" => "prisma",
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
    // gpui-component 0.5.0 does not bundle tree-sitter-hcl or tree-sitter-prisma-io,
    // so highlight these two languages directly through the same One Light/Dark themes.
    if matches!(lang, "hcl" | "prisma") {
        let tokens = if lang == "hcl" { tokenize_hcl(lines) } else { tokenize_prisma(lines) };
        let apply = |theme: &HighlightTheme| apply_tokens(&tokens, theme);
        return Some(Highlights {
            light: if want_light { apply(&ONE_LIGHT) } else { Vec::new() },
            dark: if want_dark { apply(&ONE_DARK) } else { Vec::new() },
        });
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

type TokenLine = Vec<(Range<usize>, &'static str)>;

fn apply_tokens(tokens: &[TokenLine], theme: &HighlightTheme) -> Vec<LineStyles> {
    tokens
        .iter()
        .map(|line| {
            line.iter()
                .filter_map(|(range, capture)| {
                    if range.is_empty() {
                        return None;
                    }
                    let style = theme.style.syntax.style(capture)?;
                    if style == HighlightStyle::default() {
                        return None;
                    }
                    Some((range.clone(), style))
                })
                .collect()
        })
        .collect()
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_hcl_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_' || b == b'-'
}

fn is_prisma_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn scan_number(bytes: &[u8], start: usize) -> usize {
    let mut i = start;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
    }
    if i + 1 < bytes.len() && bytes[i] == b'.' && bytes[i + 1].is_ascii_digit() {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let mut e = i + 1;
        if e < bytes.len() && (bytes[e] == b'+' || bytes[e] == b'-') {
            e += 1;
        }
        let digits_start = e;
        while e < bytes.len() && bytes[e].is_ascii_digit() {
            e += 1;
        }
        if e > digits_start {
            i = e;
        }
    }
    i
}

fn scan_quoted_string_simple(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i = (i + 2).min(bytes.len()),
            b'"' => return i + 1,
            _ => i += 1,
        }
    }
    bytes.len()
}

fn scan_hcl_template_expr(s: &str, bytes: &[u8], mut i: usize, out: &mut TokenLine) -> usize {
    let mut brace_depth = 1usize;
    let mut prev_dot = false;
    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b == b'~' && i + 1 < bytes.len() && bytes[i + 1] == b'}' && brace_depth == 1 {
            out.push((i..i + 2, "punctuation.special"));
            return i + 2;
        }
        if b == b'}' {
            brace_depth -= 1;
            if brace_depth == 0 {
                out.push((i..i + 1, "punctuation.special"));
                return i + 1;
            }
            out.push((i..i + 1, "punctuation.bracket"));
            i += 1;
            prev_dot = false;
            continue;
        }
        if b == b'{' {
            brace_depth += 1;
            out.push((i..i + 1, "punctuation.bracket"));
            i += 1;
            prev_dot = false;
            continue;
        }
        if b == b'"' {
            i = scan_hcl_string(s, bytes, i, false, out);
            prev_dot = false;
            continue;
        }
        if b.is_ascii_digit() {
            let end = scan_number(bytes, i);
            out.push((i..end, "number"));
            i = end;
            prev_dot = false;
            continue;
        }
        if is_ident_start(b) {
            let mut end = i + 1;
            while end < bytes.len() && is_hcl_ident_continue(bytes[end]) {
                end += 1;
            }
            let word = &s[i..end];
            let next = skip_ws(bytes, end);
            let capture = if next < bytes.len() && bytes[next] == b'(' {
                "function"
            } else if prev_dot {
                "property"
            } else if matches!(word, "true" | "false") {
                "boolean"
            } else if word == "null" {
                "constant"
            } else if matches!(word, "for" | "in" | "if" | "else" | "endif" | "endfor") {
                "keyword"
            } else if matches!(
                word,
                "var" | "local" | "module" | "data" | "each" | "count" | "self" | "path" | "terraform"
            ) {
                "variable.special"
            } else {
                "variable"
            };
            out.push((i..end, capture));
            i = end;
            prev_dot = false;
            continue;
        }
        if let Some((len, cap)) = scan_hcl_punct(bytes, i) {
            prev_dot = &bytes[i..i + len] == b".";
            out.push((i..i + len, cap));
            i += len;
            continue;
        }
        i += s[i..].chars().next().map_or(1, char::len_utf8);
        prev_dot = false;
    }
    i
}

fn scan_hcl_string(
    s: &str,
    bytes: &[u8],
    start: usize,
    is_block_label: bool,
    out: &mut TokenLine,
) -> usize {
    let string_cap = if is_block_label { "string.special" } else { "string" };
    out.push((start..start + 1, string_cap));
    let mut i = start + 1;
    let mut seg_start = i;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\\' && i + 1 < bytes.len() {
            if seg_start < i {
                out.push((seg_start..i, string_cap));
            }
            let esc_end = (i + 2).min(bytes.len());
            out.push((i..esc_end, "string.escape"));
            i = esc_end;
            seg_start = i;
            continue;
        }
        if !is_block_label && (b == b'$' || b == b'%') && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if seg_start < i {
                out.push((seg_start..i, string_cap));
            }
            let open_end = if i + 2 < bytes.len() && bytes[i + 2] == b'~' { i + 3 } else { i + 2 };
            out.push((i..open_end, "punctuation.special"));
            i = scan_hcl_template_expr(s, bytes, open_end, out);
            seg_start = i;
            continue;
        }
        if b == b'"' {
            if seg_start < i {
                out.push((seg_start..i, string_cap));
            }
            out.push((i..i + 1, string_cap));
            return i + 1;
        }
        i += 1;
    }
    if seg_start < bytes.len() {
        out.push((seg_start..bytes.len(), string_cap));
    }
    bytes.len()
}

fn scan_hcl_punct(bytes: &[u8], i: usize) -> Option<(usize, &'static str)> {
    let rest = &bytes[i..];
    if rest.starts_with(b"...") {
        return Some((3, "punctuation.special"));
    }
    if rest.starts_with(b"[*]") {
        return Some((3, "punctuation.delimiter"));
    }
    if rest.starts_with(b"!=")
        || rest.starts_with(b"==")
        || rest.starts_with(b"<=")
        || rest.starts_with(b">=")
        || rest.starts_with(b"&&")
        || rest.starts_with(b"||")
        || rest.starts_with(b"=>")
    {
        return Some((2, "operator"));
    }
    if rest.starts_with(b".*") {
        return Some((2, "punctuation.delimiter"));
    }
    match bytes[i] {
        b'!' | b'%' | b'*' | b'+' | b'-' | b'/' | b'<' | b'=' | b'>' | b'?' | b':' => {
            Some((1, "operator"))
        }
        b'.' | b',' => Some((1, "punctuation.delimiter")),
        b'(' | b')' | b'[' | b']' | b'{' | b'}' => Some((1, "punctuation.bracket")),
        _ => None,
    }
}

fn is_hcl_block_header(s: &str, bytes: &[u8], after_ident: usize) -> bool {
    let mut i = skip_ws(bytes, after_ident);
    while i < bytes.len() {
        match bytes[i] {
            b'{' => return true,
            b'"' => {
                i = skip_ws(bytes, scan_quoted_string_simple(bytes, i));
            }
            b if is_ident_start(b) => {
                i += 1;
                while i < bytes.len() && is_hcl_ident_continue(bytes[i]) {
                    i += 1;
                }
                i = skip_ws(bytes, i);
                // Avoid misclassifying `foo = bar` or expressions.
                if i >= bytes.len() || (bytes[i] != b'"' && bytes[i] != b'{' && !is_ident_start(bytes[i])) {
                    return false;
                }
            }
            _ => {
                let _ = s;
                return false;
            }
        }
    }
    false
}

fn scan_hcl_heredoc_line(s: &str, out: &mut TokenLine) {
    let bytes = s.as_bytes();
    let mut i = 0;
    let mut seg_start = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if (b == b'$' || b == b'%') && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if seg_start < i {
                out.push((seg_start..i, "string"));
            }
            let open_end = if i + 2 < bytes.len() && bytes[i + 2] == b'~' { i + 3 } else { i + 2 };
            out.push((i..open_end, "punctuation.special"));
            i = scan_hcl_template_expr(s, bytes, open_end, out);
            seg_start = i;
            continue;
        }
        i += 1;
    }
    if seg_start < bytes.len() {
        out.push((seg_start..bytes.len(), "string"));
    }
}

fn tokenize_hcl(lines: &[SharedString]) -> Vec<TokenLine> {
    #[derive(Default)]
    enum HclState {
        #[default]
        Normal,
        BlockComment,
        Heredoc { marker: String, strip_indent: bool },
    }

    let mut state = HclState::default();
    let mut result = Vec::with_capacity(lines.len());

    for line in lines {
        let s: &str = line.as_ref();
        let bytes = s.as_bytes();
        let mut out = TokenLine::new();
        let mut i = 0;
        let mut pending_heredoc: Option<(String, bool)> = None;
        let mut in_block_header = false;
        let mut seen_token = false;
        let mut prev_dot = false;

        if let HclState::Heredoc { marker, strip_indent } = &state {
            let trimmed = if *strip_indent { s.trim_start() } else { s };
            if trimmed == marker.as_str() {
                let start = s.len() - trimmed.len();
                out.push((start..s.len(), "punctuation.special"));
                state = HclState::Normal;
            } else {
                scan_hcl_heredoc_line(s, &mut out);
            }
            result.push(out);
            continue;
        }

        while i < bytes.len() {
            if matches!(state, HclState::BlockComment) {
                if let Some(rel) = s[i..].find("*/") {
                    let end = i + rel + 2;
                    out.push((i..end, "comment"));
                    i = end;
                    state = HclState::Normal;
                } else {
                    out.push((i..bytes.len(), "comment"));
                    break;
                }
                continue;
            }

            let b = bytes[i];
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if b == b'#' || (b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/') {
                out.push((i..bytes.len(), "comment"));
                break;
            }
            if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'*' {
                state = HclState::BlockComment;
                if let Some(rel) = s[i + 2..].find("*/") {
                    let end = i + 2 + rel + 2;
                    out.push((i..end, "comment"));
                    i = end;
                    state = HclState::Normal;
                } else {
                    out.push((i..bytes.len(), "comment"));
                    break;
                }
                continue;
            }
            if b == b'<' && i + 1 < bytes.len() && bytes[i + 1] == b'<' {
                let strip = i + 2 < bytes.len() && bytes[i + 2] == b'-';
                let m_start = i + if strip { 3 } else { 2 };
                let mut m_end = m_start;
                if m_end < bytes.len() && is_ident_start(bytes[m_end]) {
                    m_end += 1;
                    while m_end < bytes.len() && is_hcl_ident_continue(bytes[m_end]) {
                        m_end += 1;
                    }
                    out.push((i..m_end, "punctuation.special"));
                    pending_heredoc = Some((s[m_start..m_end].to_string(), strip));
                    i = m_end;
                    seen_token = true;
                    prev_dot = false;
                    continue;
                }
            }
            if b == b'"' {
                i = scan_hcl_string(s, bytes, i, in_block_header, &mut out);
                seen_token = true;
                prev_dot = false;
                continue;
            }
            if b.is_ascii_digit() {
                let end = scan_number(bytes, i);
                out.push((i..end, "number"));
                i = end;
                seen_token = true;
                prev_dot = false;
                continue;
            }
            if is_ident_start(b) {
                let mut end = i + 1;
                while end < bytes.len() && is_hcl_ident_continue(bytes[end]) {
                    end += 1;
                }
                let word = &s[i..end];
                let next = skip_ws(bytes, end);
                let followed_by_single_eq =
                    next < bytes.len() && bytes[next] == b'=' && bytes.get(next + 1) != Some(&b'=') && bytes.get(next + 1) != Some(&b'>');
                let is_root_var = matches!(
                    word,
                    "var" | "local" | "module" | "data" | "each" | "count" | "self" | "path" | "terraform"
                );
                let capture = if !seen_token && is_hcl_block_header(s, bytes, end) {
                    in_block_header = true;
                    "type"
                } else if next < bytes.len() && bytes[next] == b'(' {
                    "function"
                } else if prev_dot {
                    "property"
                } else if followed_by_single_eq && !is_root_var {
                    "property"
                } else if matches!(word, "true" | "false") {
                    "boolean"
                } else if word == "null" {
                    "constant"
                } else if matches!(word, "for" | "in" | "if" | "else" | "endif" | "endfor") {
                    "keyword"
                } else if is_root_var {
                    "variable.special"
                } else {
                    "variable"
                };
                out.push((i..end, capture));
                i = end;
                seen_token = true;
                prev_dot = false;
                continue;
            }
            if b == b'{' {
                in_block_header = false;
            }
            if let Some((len, cap)) = scan_hcl_punct(bytes, i) {
                prev_dot = &bytes[i..i + len] == b".";
                out.push((i..i + len, cap));
                i += len;
                seen_token = true;
                continue;
            }
            i += s[i..].chars().next().map_or(1, char::len_utf8);
            seen_token = true;
            prev_dot = false;
        }

        if let Some((marker, strip_indent)) = pending_heredoc {
            state = HclState::Heredoc { marker, strip_indent };
        }
        result.push(out);
    }

    result
}

fn tokenize_prisma(lines: &[SharedString]) -> Vec<TokenLine> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum PrismaBlock {
        TopLevel,
        TypeDecl,
        EnumDecl,
        ConfigDecl,
    }

    let mut in_block_comment = false;
    let mut block = PrismaBlock::TopLevel;
    let mut pending_block: Option<PrismaBlock> = None;
    let mut brace_depth = 0usize;
    let mut paren_depth = 0usize;
    let mut result = Vec::with_capacity(lines.len());

    for line in lines {
        let s: &str = line.as_ref();
        let bytes = s.as_bytes();
        let mut out = TokenLine::new();
        let mut i = 0;
        let mut line_idents = 0usize;

        while i < bytes.len() {
            if in_block_comment {
                if let Some(rel) = s[i..].find("*/") {
                    let end = i + rel + 2;
                    out.push((i..end, "comment"));
                    i = end;
                    in_block_comment = false;
                } else {
                    out.push((i..bytes.len(), "comment"));
                    break;
                }
                continue;
            }

            let b = bytes[i];
            if b.is_ascii_whitespace() {
                i += 1;
                continue;
            }
            if b == b'/' && bytes[i..].starts_with(b"///") {
                out.push((i..bytes.len(), "comment.doc"));
                break;
            }
            if b == b'/' && bytes[i..].starts_with(b"//") {
                out.push((i..bytes.len(), "comment"));
                break;
            }
            if b == b'/' && bytes[i..].starts_with(b"/*") {
                in_block_comment = true;
                if let Some(rel) = s[i + 2..].find("*/") {
                    let end = i + 2 + rel + 2;
                    out.push((i..end, "comment"));
                    i = end;
                    in_block_comment = false;
                } else {
                    out.push((i..bytes.len(), "comment"));
                    break;
                }
                continue;
            }
            if b == b'"' {
                let end = scan_quoted_string_simple(bytes, i);
                out.push((i..end, "string"));
                i = end;
                continue;
            }
            if b == b'@' {
                let mut end = if i + 1 < bytes.len() && bytes[i + 1] == b'@' { i + 2 } else { i + 1 };
                while end < bytes.len() && (is_prisma_ident_continue(bytes[end]) || bytes[end] == b'.') {
                    end += 1;
                }
                out.push((i..end, "attribute"));
                i = end;
                continue;
            }
            if b.is_ascii_digit() {
                let end = scan_number(bytes, i);
                out.push((i..end, "number"));
                i = end;
                continue;
            }
            if is_ident_start(b) {
                let mut end = i + 1;
                while end < bytes.len() && is_prisma_ident_continue(bytes[end]) {
                    end += 1;
                }
                let word = &s[i..end];
                let next = skip_ws(bytes, end);
                let capture = if paren_depth > 0 {
                    if matches!(word, "true" | "false") {
                        "boolean"
                    } else if word == "null" {
                        "constant"
                    } else if next < bytes.len() && bytes[next] == b'(' {
                        "function"
                    } else if next < bytes.len() && bytes[next] == b':' {
                        "property"
                    } else {
                        "constant"
                    }
                } else if brace_depth == 0 {
                    match word {
                        "datasource" | "generator" => {
                            pending_block = Some(PrismaBlock::ConfigDecl);
                            "keyword"
                        }
                        "model" | "view" | "type" => {
                            pending_block = Some(PrismaBlock::TypeDecl);
                            "keyword"
                        }
                        "enum" => {
                            pending_block = Some(PrismaBlock::EnumDecl);
                            "keyword"
                        }
                        _ => match pending_block {
                            Some(PrismaBlock::ConfigDecl) => "variable.special",
                            Some(PrismaBlock::TypeDecl | PrismaBlock::EnumDecl) => "type",
                            _ => {
                                if next < bytes.len() && bytes[next] == b'(' {
                                    "function"
                                } else {
                                    "variable"
                                }
                            }
                        },
                    }
                } else {
                    match block {
                        PrismaBlock::ConfigDecl => {
                            if matches!(word, "true" | "false") {
                                "boolean"
                            } else if word == "null" {
                                "constant"
                            } else if next < bytes.len() && bytes[next] == b'=' {
                                "property"
                            } else if next < bytes.len() && bytes[next] == b'(' {
                                "function"
                            } else {
                                "variable"
                            }
                        }
                        PrismaBlock::EnumDecl => {
                            if line_idents == 0 {
                                "constant"
                            } else {
                                "variable"
                            }
                        }
                        PrismaBlock::TypeDecl => {
                            if line_idents == 0 {
                                "property"
                            } else if line_idents == 1 {
                                "type"
                            } else if matches!(word, "true" | "false") {
                                "boolean"
                            } else if word == "null" {
                                "constant"
                            } else if next < bytes.len() && bytes[next] == b'(' {
                                "function"
                            } else {
                                "variable"
                            }
                        }
                        PrismaBlock::TopLevel => "variable",
                    }
                };
                line_idents += 1;
                out.push((i..end, capture));
                i = end;
                continue;
            }
            match b {
                b'{' => {
                    if brace_depth == 0 {
                        block = pending_block.take().unwrap_or(PrismaBlock::TopLevel);
                    }
                    brace_depth += 1;
                    out.push((i..i + 1, "punctuation.bracket"));
                }
                b'}' => {
                    brace_depth = brace_depth.saturating_sub(1);
                    if brace_depth == 0 {
                        block = PrismaBlock::TopLevel;
                        pending_block = None;
                    }
                    out.push((i..i + 1, "punctuation.bracket"));
                }
                b'(' => {
                    paren_depth += 1;
                    out.push((i..i + 1, "punctuation.bracket"));
                }
                b')' => {
                    paren_depth = paren_depth.saturating_sub(1);
                    out.push((i..i + 1, "punctuation.bracket"));
                }
                b'[' | b']' => out.push((i..i + 1, "punctuation.bracket")),
                b',' | b'.' | b':' => out.push((i..i + 1, "punctuation.delimiter")),
                b'=' | b'?' => out.push((i..i + 1, "operator")),
                _ => {}
            }
            i += s[i..].chars().next().map_or(1, char::len_utf8);
        }

        result.push(out);
    }

    result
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
        assert_eq!(language("infra/main.tf"), Some("hcl"));
        assert_eq!(language("prod.tfvars"), Some("hcl"));
        assert_eq!(language("app.hcl"), Some("hcl"));
        assert_eq!(language("prisma/schema.prisma"), Some("prisma"));
    }

    #[test]
    fn highlights_hcl_with_one_theme_colors() {
        let lines = [
            "resource \"aws_instance\" \"web\" {",
            "  ami   = var.ami # pinned",
            "  tags  = local.tags",
            "  count = length(var.items)",
            "  note  = <<EOF",
            "hello ${var.name}",
            "EOF",
            "}",
        ]
        .map(SharedString::from);
        let h = highlight("hcl", &lines).expect("hcl highlighter");
        let plain = super::ONE_DARK.style.editor_foreground;
        let coloured = |n: usize, word: &str| {
            let at = lines[n].find(word).unwrap();
            h.dark[n].iter().any(|(r, s)| {
                r.start <= at && at + word.len() <= r.end && s.color.is_some() && s.color != plain
            })
        };
        for (n, word) in [
            (0, "resource"),
            (0, "aws_instance"),
            (1, "ami"),
            (1, "var"),
            (1, "# pinned"),
            (2, "local"),
            (3, "length"),
            (4, "<<EOF"),
            (5, "var"),
            (6, "EOF"),
        ] {
            assert!(coloured(n, word), "{word:?} on line {n} should be coloured");
        }
        for (n, styles) in h.light.iter().enumerate() {
            assert!(styles.iter().all(|(r, _)| r.end <= lines[n].len()));
        }
    }

    #[test]
    fn highlights_prisma_with_one_theme_colors() {
        let lines = [
            "/// Application user",
            "datasource db {",
            "  provider = \"postgresql\"",
            "  url      = env(\"DATABASE_URL\")",
            "}",
            "model User {",
            "  id    Int     @id @default(autoincrement())",
            "  email String? @unique",
            "  @@map(\"users\")",
            "}",
            "enum Role {",
            "  ADMIN",
            "}",
        ]
        .map(SharedString::from);
        let h = highlight("prisma", &lines).expect("prisma highlighter");
        let plain = super::ONE_DARK.style.editor_foreground;
        let coloured = |n: usize, word: &str| {
            let at = lines[n].find(word).unwrap();
            h.dark[n].iter().any(|(r, s)| {
                r.start <= at && at + word.len() <= r.end && s.color.is_some() && s.color != plain
            })
        };
        for (n, word) in [
            (0, "/// Application user"),
            (1, "datasource"),
            (1, "db"),
            (2, "provider"),
            (2, "postgresql"),
            (3, "env"),
            (5, "model"),
            (5, "User"),
            (6, "id"),
            (6, "Int"),
            (6, "@id"),
            (6, "@default"),
            (6, "autoincrement"),
            (7, "?"),
            (8, "@@map"),
            (10, "enum"),
            (10, "Role"),
            (11, "ADMIN"),
        ] {
            assert!(coloured(n, word), "{word:?} on line {n} should be coloured");
        }
        for (n, styles) in h.dark.iter().enumerate() {
            assert!(styles.iter().all(|(r, _)| r.end <= lines[n].len()));
        }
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
