//! Pure-Rust offline Mermaid diagram rendering and SVG rasterization via `resvg`.
//! Renders common Mermaid diagram types (`flowchart`/`graph`, `sequenceDiagram`,
//! `stateDiagram`/`stateDiagram-v2`, `pie`) into themed SVG and caches rasterized
//! PNGs under the system temp directory.
use resvg::{tiny_skia, usvg};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    f32::consts::PI,
    path::{Path, PathBuf},
    sync::{
        Arc, LazyLock,
        atomic::{AtomicU64, Ordering},
    },
    time::UNIX_EPOCH,
};

/// Render scale factor for crisp Retina output.
pub const RENDER_SCALE: f32 = 2.0;

/// Maximum PNG pixel width produced by `render_mermaid`.
const MERMAID_MAX_WIDTH: u32 = 2400;

/// Hard pixel dimension cap passed to `tiny_skia::Pixmap::new`.
const MAX_PIXMAP_DIM: u32 = 8192;

static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// Whether a fenced code block language tag names Mermaid.
pub fn is_mermaid(lang: &str) -> bool {
    let tag = lang.split_whitespace().next().unwrap_or(lang);
    tag.eq_ignore_ascii_case("mermaid") || tag.eq_ignore_ascii_case("mmd")
}

fn font_db() -> Arc<usvg::fontdb::Database> {
    static FONTS: LazyLock<Arc<usvg::fontdb::Database>> = LazyLock::new(|| {
        let mut db = usvg::fontdb::Database::new();
        db.load_system_fonts();
        Arc::new(db)
    });
    FONTS.clone()
}

fn cache_dir() -> PathBuf {
    std::env::temp_dir().join("chat-mermaid-cache")
}

fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for part in parts {
        hasher.update((part.len() as u64).to_le_bytes());
        hasher.update(part);
    }
    hex::encode(hasher.finalize())
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Option<()> {
    let parent = path.parent()?;
    std::fs::create_dir_all(parent).ok()?;
    let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let stem = path.file_stem()?.to_string_lossy();
    let tmp = parent.join(format!(".tmp-{}-{seq}-{stem}.png", std::process::id()));
    std::fs::write(&tmp, bytes).ok()?;
    std::fs::rename(&tmp, path).ok()
}

fn rasterize_svg_to_path(
    svg: &str,
    resources_dir: Option<&Path>,
    max_width: u32,
    out_path: &Path,
) -> Option<PathBuf> {
    if out_path.is_file() && std::fs::metadata(out_path).is_ok_and(|m| m.len() > 0) {
        return Some(out_path.to_path_buf());
    }
    let options = usvg::Options {
        resources_dir: resources_dir.map(Path::to_path_buf),
        fontdb: font_db(),
        font_family: "Helvetica".to_string(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &options).ok()?;
    let size = tree.size();
    let natural_w = size.width();
    let natural_h = size.height();
    if natural_w <= 0.0 || natural_h <= 0.0 || !natural_w.is_finite() || !natural_h.is_finite() {
        return None;
    }

    let cap_w = max_width.clamp(1, MAX_PIXMAP_DIM) as f32;
    let mut scale = RENDER_SCALE;
    if natural_w * scale > cap_w {
        scale = cap_w / natural_w;
    }
    if natural_h * scale > MAX_PIXMAP_DIM as f32 {
        scale = (MAX_PIXMAP_DIM as f32 / natural_h).min(scale);
    }
    let w = (natural_w * scale).ceil().clamp(1.0, MAX_PIXMAP_DIM as f32) as u32;
    let h = (natural_h * scale).ceil().clamp(1.0, MAX_PIXMAP_DIM as f32) as u32;

    let mut pixmap = tiny_skia::Pixmap::new(w, h)?;
    resvg::render(
        &tree,
        tiny_skia::Transform::from_scale(scale, scale),
        &mut pixmap.as_mut(),
    );

    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for p in pixmap.pixels() {
        let c = p.demultiply();
        rgba.extend_from_slice(&[c.red(), c.green(), c.blue(), c.alpha()]);
    }
    let mut png = Vec::new();
    image::RgbaImage::from_raw(w, h, rgba)?
        .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
        .ok()?;
    write_atomic(out_path, &png)?;
    Some(out_path.to_path_buf())
}

/// Rasterize an SVG document string to a cached PNG file under the temp cache
/// dir, keyed by content hash and `max_width`.
pub fn rasterize_svg(svg: &str, max_width: u32) -> Option<PathBuf> {
    let mw = max_width.to_le_bytes();
    let key = sha256_hex(&[b"svg", svg.as_bytes(), &mw]);
    let out_path = cache_dir().join(format!("svg-{key}.png"));
    rasterize_svg_to_path(svg, None, max_width, &out_path)
}

/// Rasterize an SVG file on disk to a cached PNG file keyed by path, mtime,
/// file size, and `max_width`.
pub fn rasterize_svg_file(path: &Path, max_width: u32) -> Option<PathBuf> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() {
        return None;
    }
    let mtime_nanos = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let key = sha256_hex(&[
        b"svg-file",
        path.to_string_lossy().as_bytes(),
        &mtime_nanos.to_le_bytes(),
        &meta.len().to_le_bytes(),
        &max_width.to_le_bytes(),
    ]);
    let out_path = cache_dir().join(format!("svgfile-{key}.png"));
    if out_path.is_file() && std::fs::metadata(&out_path).is_ok_and(|m| m.len() > 0) {
        return Some(out_path);
    }
    let svg = std::fs::read_to_string(path).ok()?;
    rasterize_svg_to_path(&svg, path.parent(), max_width, &out_path)
}

/// Read the logical width/height of an SVG file on disk via `usvg`.
pub fn svg_size_file(path: &Path) -> Option<(f32, f32)> {
    let svg = std::fs::read_to_string(path).ok()?;
    svg_size(&svg)
}

/// Read the logical width/height of an SVG string via `usvg`.
pub fn svg_size(svg: &str) -> Option<(f32, f32)> {
    let options = usvg::Options {
        fontdb: font_db(),
        font_family: "Helvetica".to_string(),
        ..Default::default()
    };
    let tree = usvg::Tree::from_str(svg, &options).ok()?;
    let size = tree.size();
    let (w, h) = (size.width(), size.height());
    (w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite()).then_some((w, h))
}

/// Parse and render Mermaid source into a cached PNG file matching light/dark
/// theme. Returns `None` for unsupported, incomplete, or unparseable diagrams.
pub fn render_mermaid(source: &str, dark: bool) -> Option<PathBuf> {
    let theme_tag: &[u8] = if dark { b"dark" } else { b"light" };
    let key = sha256_hex(&[b"mermaid-v1", theme_tag, source.as_bytes()]);
    let out_path = cache_dir().join(format!("mmd-{key}.png"));
    if out_path.is_file() && std::fs::metadata(&out_path).is_ok_and(|m| m.len() > 0) {
        return Some(out_path);
    }
    let svg = std::panic::catch_unwind(|| mermaid_to_svg(source, dark)).ok()??;
    rasterize_svg_to_path(&svg, None, MERMAID_MAX_WIDTH, &out_path)
}

/// Convert supported Mermaid diagram syntax into a crisp themed SVG document.
pub(crate) fn mermaid_to_svg(source: &str, dark: bool) -> Option<String> {
    let lines = preprocess_lines(source);
    let first = lines.first()?.as_str();
    let theme = Theme::new(dark);

    if let Some(dir) = parse_flowchart_header(first) {
        let diag = parse_flowchart(&lines[1..], dir)?;
        return Some(render_graph_svg(&diag, &theme));
    }
    if first.eq_ignore_ascii_case("sequenceDiagram") {
        let diag = parse_sequence(&lines[1..])?;
        return Some(render_sequence_svg(&diag, &theme));
    }
    if first.eq_ignore_ascii_case("stateDiagram") || first.eq_ignore_ascii_case("stateDiagram-v2")
    {
        let diag = parse_state_diagram(&lines[1..])?;
        return Some(render_graph_svg(&diag, &theme));
    }
    if is_pie_header(first) {
        let diag = parse_pie(&lines)?;
        return Some(render_pie_svg(&diag, &theme));
    }
    None
}

// ---------------------------------------------------------------------------
// Theme & SVG helpers
// ---------------------------------------------------------------------------

struct Theme {
    bg: &'static str,
    node_fill: &'static str,
    node_stroke: &'static str,
    start_fill: &'static str,
    subgraph_fill: &'static str,
    subgraph_stroke: &'static str,
    text: &'static str,
    muted: &'static str,
    edge: &'static str,
    edge_label_bg: &'static str,
    note_fill: &'static str,
    note_stroke: &'static str,
    activation_fill: &'static str,
    block_fill: &'static str,
    slices: [&'static str; 8],
}

impl Theme {
    fn new(dark: bool) -> Self {
        if dark {
            Self {
                bg: "#1b1d24",
                node_fill: "#262936",
                node_stroke: "#4c546d",
                start_fill: "#e2e8f0",
                subgraph_fill: "#21242e",
                subgraph_stroke: "#3c4357",
                text: "#e6e8f0",
                muted: "#9aa3b8",
                edge: "#7c87a3",
                edge_label_bg: "#1b1d24",
                note_fill: "#2f2c22",
                note_stroke: "#8f7a3d",
                activation_fill: "#343b50",
                block_fill: "#222633",
                slices: [
                    "#60a5fa", "#34d399", "#fbbf24", "#f87171", "#a78bfa", "#f472b6", "#38bdf8",
                    "#fb923c",
                ],
            }
        } else {
            Self {
                bg: "#f8f9fb",
                node_fill: "#ffffff",
                node_stroke: "#cbd5e1",
                start_fill: "#1e293b",
                subgraph_fill: "#f1f5f9",
                subgraph_stroke: "#cbd5e1",
                text: "#1e293b",
                muted: "#64748b",
                edge: "#64748b",
                edge_label_bg: "#f8f9fb",
                note_fill: "#fef9c3",
                note_stroke: "#ca8a04",
                activation_fill: "#e2e8f0",
                block_fill: "#f1f5f9",
                slices: [
                    "#3b82f6", "#10b981", "#f59e0b", "#ef4444", "#8b5cf6", "#ec4899", "#06b6d4",
                    "#f97316",
                ],
            }
        }
    }
}

fn escape_xml(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

fn split_label_lines(raw: &str) -> Vec<String> {
    let s = raw
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<BR/>", "\n")
        .replace("<BR>", "\n")
        .replace("<br>", "\n")
        .replace("\\n", "\n");
    let lines: Vec<String> = s.lines().map(|l| l.trim().to_string()).collect();
    if lines.is_empty() {
        vec![String::new()]
    } else {
        lines
    }
}

fn approx_text_width(s: &str, font_size: f32) -> f32 {
    let units: f32 = s
        .chars()
        .map(|c| {
            if c.is_ascii_uppercase() || matches!(c, 'm' | 'w' | 'M' | 'W') {
                0.68
            } else if c.is_ascii_punctuation() || c == 'i' || c == 'l' || c == ' ' {
                0.35
            } else if c.is_ascii() {
                0.56
            } else {
                0.95
            }
        })
        .sum();
    units * font_size
}

fn svg_text_lines(
    x: f32,
    center_y: f32,
    lines: &[String],
    font_size: f32,
    line_height: f32,
    fill: &str,
    weight: &str,
    anchor: &str,
) -> String {
    let total_h = lines.len() as f32 * line_height;
    let first_y = center_y - total_h / 2.0 + line_height * 0.5 + font_size * 0.35;
    let mut out = format!(
        r#"<text x="{x:.1}" y="{first_y:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="{font_size:.1}" font-weight="{weight}" fill="{fill}" text-anchor="{anchor}">"#
    );
    for (i, line) in lines.iter().enumerate() {
        if i == 0 {
            out.push_str(&escape_xml(line));
        } else {
            out.push_str(&format!(
                r#"<tspan x="{x:.1}" dy="{line_height:.1}">{}</tspan>"#,
                escape_xml(line)
            ));
        }
    }
    out.push_str("</text>");
    out
}

fn arrowhead_polygon(tip_x: f32, tip_y: f32, dir_x: f32, dir_y: f32, len: f32, half_w: f32, fill: &str) -> String {
    let norm = (dir_x * dir_x + dir_y * dir_y).sqrt().max(1e-4);
    let (ux, uy) = (dir_x / norm, dir_y / norm);
    let (px, py) = (-uy, ux);
    let bx = tip_x - ux * len;
    let by = tip_y - uy * len;
    let l_x = bx + px * half_w;
    let l_y = by + py * half_w;
    let r_x = bx - px * half_w;
    let r_y = by - py * half_w;
    format!(
        r#"<polygon points="{tip_x:.1},{tip_y:.1} {l_x:.1},{l_y:.1} {r_x:.1},{r_y:.1}" fill="{fill}"/>"#
    )
}

fn open_arrowhead(tip_x: f32, tip_y: f32, dir_x: f32, dir_y: f32, len: f32, half_w: f32, stroke: &str) -> String {
    let norm = (dir_x * dir_x + dir_y * dir_y).sqrt().max(1e-4);
    let (ux, uy) = (dir_x / norm, dir_y / norm);
    let (px, py) = (-uy, ux);
    let bx = tip_x - ux * len;
    let by = tip_y - uy * len;
    format!(
        r#"<path d="M {:.1} {:.1} L {tip_x:.1} {tip_y:.1} L {:.1} {:.1}" fill="none" stroke="{stroke}" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round"/>"#,
        bx + px * half_w,
        by + py * half_w,
        bx - px * half_w,
        by - py * half_w,
    )
}

/// Strip YAML frontmatter (`--- ... ---`), `%%` comments, and blank lines.
fn preprocess_lines(source: &str) -> Vec<String> {
    let mut raw_lines: Vec<&str> = source.lines().collect();
    if raw_lines.first().is_some_and(|l| l.trim() == "---")
        && let Some(end) = raw_lines.iter().skip(1).position(|l| l.trim() == "---")
    {
        raw_lines = raw_lines[end + 2..].to_vec();
    }
    raw_lines
        .into_iter()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("%%"))
        .map(str::to_string)
        .collect()
}

// ---------------------------------------------------------------------------
// Graph model shared by Flowchart & State Diagram
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Direction {
    TopDown,
    BottomUp,
    LeftRight,
    RightLeft,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NodeShape {
    Rect,
    Rounded,
    Stadium,
    Subroutine,
    Cylinder,
    Circle,
    Diamond,
    Hexagon,
    StateStart,
    StateEnd,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EdgeStyle {
    Solid,
    Dotted,
    Thick,
}

struct GraphNode {
    label: String,
    shape: NodeShape,
    explicit_label: bool,
    subgraph: Option<usize>,
}

struct GraphEdge {
    from: usize,
    to: usize,
    label: Option<String>,
    style: EdgeStyle,
    arrow_end: bool,
    arrow_start: bool,
}

struct Subgraph {
    title: String,
}

struct GraphDiagram {
    direction: Direction,
    nodes: Vec<GraphNode>,
    node_index: HashMap<String, usize>,
    edges: Vec<GraphEdge>,
    subgraphs: Vec<Subgraph>,
}

impl GraphDiagram {
    fn new(direction: Direction) -> Self {
        Self {
            direction,
            nodes: Vec::new(),
            node_index: HashMap::new(),
            edges: Vec::new(),
            subgraphs: Vec::new(),
        }
    }

    fn upsert_node(
        &mut self,
        id: &str,
        label: Option<String>,
        shape: Option<NodeShape>,
        subgraph: Option<usize>,
    ) -> usize {
        if let Some(&idx) = self.node_index.get(id) {
            let node = &mut self.nodes[idx];
            if let Some(lbl) = label
                && (!node.explicit_label || !lbl.is_empty())
            {
                node.label = lbl;
                node.explicit_label = true;
            }
            if let Some(sh) = shape {
                node.shape = sh;
            }
            if node.subgraph.is_none() {
                node.subgraph = subgraph;
            }
            idx
        } else {
            let idx = self.nodes.len();
            let explicit_label = label.is_some();
            self.nodes.push(GraphNode {
                label: label.unwrap_or_else(|| id.to_string()),
                shape: shape.unwrap_or(NodeShape::Rect),
                explicit_label,
                subgraph,
            });
            self.node_index.insert(id.to_string(), idx);
            idx
        }
    }
}

// ---------------------------------------------------------------------------
// Flowchart / Graph parser
// ---------------------------------------------------------------------------

fn parse_flowchart_header(line: &str) -> Option<Direction> {
    let mut parts = line.split_whitespace();
    let kind = parts.next()?;
    if !kind.eq_ignore_ascii_case("flowchart") && !kind.eq_ignore_ascii_case("graph") {
        return None;
    }
    let dir = match parts.next() {
        None => Direction::TopDown,
        Some(d) if d.eq_ignore_ascii_case("TD") || d.eq_ignore_ascii_case("TB") => {
            Direction::TopDown
        }
        Some(d) if d.eq_ignore_ascii_case("BT") => Direction::BottomUp,
        Some(d) if d.eq_ignore_ascii_case("LR") => Direction::LeftRight,
        Some(d) if d.eq_ignore_ascii_case("RL") => Direction::RightLeft,
        Some(_) => return None,
    };
    if parts.next().is_some() {
        return None;
    }
    Some(dir)
}

fn is_flowchart_directive(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or("");
    matches!(
        first.to_ascii_lowercase().as_str(),
        "style" | "classdef" | "class" | "linkstyle" | "click" | "acctitle:" | "accdescr:"
    )
}

fn parse_flowchart(lines: &[String], direction: Direction) -> Option<GraphDiagram> {
    let mut graph = GraphDiagram::new(direction);
    let mut subgraph_stack: Vec<usize> = Vec::new();

    for raw_line in lines {
        // Handle trailing semicolons cleanly (allow multiple statements on one line).
        for stmt in split_semicolons(raw_line) {
            let line = stmt.trim();
            if line.is_empty() || line.starts_with("%%") {
                continue;
            }
            if is_flowchart_directive(line) {
                continue;
            }
            if let Some(rest) = strip_prefix_ci(line, "direction")
                && let Some(dir) = parse_direction_word(rest.trim())
            {
                if subgraph_stack.is_empty() {
                    graph.direction = dir;
                }
                continue;
            }
            if let Some(rest) = strip_prefix_ci(line, "subgraph")
                && (rest.is_empty() || rest.starts_with(char::is_whitespace))
            {
                let title = parse_subgraph_title(rest.trim());
                let idx = graph.subgraphs.len();
                graph.subgraphs.push(Subgraph { title });
                subgraph_stack.push(idx);
                continue;
            }
            if line.eq_ignore_ascii_case("end") {
                subgraph_stack.pop()?;
                continue;
            }

            let cur_sg = subgraph_stack.last().copied();
            let segments = parse_flowchart_chain(line)?;
            if segments.is_empty() {
                return None;
            }

            let mut prev_ids: Vec<usize> = Vec::new();
            for (group_specs, incoming_edge) in segments {
                let mut cur_ids = Vec::with_capacity(group_specs.len());
                for (id, label, shape) in group_specs {
                    cur_ids.push(graph.upsert_node(&id, label, shape, cur_sg));
                }
                if let Some(edge) = incoming_edge {
                    for &from in &prev_ids {
                        for &to in &cur_ids {
                            graph.edges.push(GraphEdge {
                                from,
                                to,
                                label: edge.label.clone(),
                                style: edge.style,
                                arrow_end: edge.arrow_end,
                                arrow_start: edge.arrow_start,
                            });
                        }
                    }
                }
                prev_ids = cur_ids;
            }
        }
    }

    if !subgraph_stack.is_empty() || graph.nodes.is_empty() {
        return None;
    }
    Some(graph)
}

fn parse_direction_word(w: &str) -> Option<Direction> {
    match w.to_ascii_uppercase().as_str() {
        "TD" | "TB" => Some(Direction::TopDown),
        "BT" => Some(Direction::BottomUp),
        "LR" => Some(Direction::LeftRight),
        "RL" => Some(Direction::RightLeft),
        _ => None,
    }
}

fn strip_prefix_ci<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    if s.len() >= prefix.len() && s[..prefix.len()].eq_ignore_ascii_case(prefix) {
        Some(&s[prefix.len()..])
    } else {
        None
    }
}

fn parse_subgraph_title(rest: &str) -> String {
    if let Some(open) = rest.find('[')
        && rest.ends_with(']')
        && open < rest.len() - 1
    {
        return strip_quotes(rest[open + 1..rest.len() - 1].trim()).to_string();
    }
    strip_quotes(rest).to_string()
}

fn strip_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn split_semicolons(line: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut in_quote = false;
    let mut depth = 0i32;
    let mut start = 0;
    for (i, c) in line.char_indices() {
        match c {
            '"' => in_quote = !in_quote,
            '[' | '(' | '{' if !in_quote => depth += 1,
            ']' | ')' | '}' if !in_quote && depth > 0 => depth -= 1,
            ';' if !in_quote && depth == 0 => {
                parts.push(&line[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(&line[start..]);
    parts
}

struct ParsedEdge {
    label: Option<String>,
    style: EdgeStyle,
    arrow_end: bool,
    arrow_start: bool,
}

type NodeSpec = (String, Option<String>, Option<NodeShape>);

fn match_arrow_at(s: &str) -> Option<(usize, ParsedEdge)> {
    // Check labeled inline arrows: `-- text -->`, `-. text .->`, `== text ==>`, `-- text ---`
    if let Some(rest) = s.strip_prefix("-- ")
        && let Some((label, end_tok_len, arrow_end)) = find_inline_edge_end(rest, &["-->", "---"])
    {
        return Some((
            3 + end_tok_len,
            ParsedEdge {
                label: Some(label),
                style: EdgeStyle::Solid,
                arrow_end,
                arrow_start: false,
            },
        ));
    }
    if let Some(rest) = s.strip_prefix("-. ")
        && let Some((label, end_tok_len, arrow_end)) = find_inline_edge_end(rest, &[".->", ".-"])
    {
        return Some((
            3 + end_tok_len,
            ParsedEdge {
                label: Some(label),
                style: EdgeStyle::Dotted,
                arrow_end,
                arrow_start: false,
            },
        ));
    }
    if let Some(rest) = s.strip_prefix("== ")
        && let Some((label, end_tok_len, arrow_end)) = find_inline_edge_end(rest, &["==>", "==="])
    {
        return Some((
            3 + end_tok_len,
            ParsedEdge {
                label: Some(label),
                style: EdgeStyle::Thick,
                arrow_end,
                arrow_start: false,
            },
        ));
    }

    const TOKENS: &[(&str, EdgeStyle, bool, bool)] = &[
        ("<-->", EdgeStyle::Solid, true, true),
        ("<-.->", EdgeStyle::Dotted, true, true),
        ("<==>", EdgeStyle::Thick, true, true),
        ("-.->", EdgeStyle::Dotted, true, false),
        ("---->", EdgeStyle::Solid, true, false),
        ("--->", EdgeStyle::Solid, true, false),
        ("-->", EdgeStyle::Solid, true, false),
        ("===>", EdgeStyle::Thick, true, false),
        ("==>", EdgeStyle::Thick, true, false),
        ("----", EdgeStyle::Solid, false, false),
        ("---", EdgeStyle::Solid, false, false),
        ("-.-", EdgeStyle::Dotted, false, false),
        ("===", EdgeStyle::Thick, false, false),
        ("->", EdgeStyle::Solid, true, false),
    ];

    for &(tok, style, arrow_end, arrow_start) in TOKENS {
        if let Some(after) = s.strip_prefix(tok) {
            let mut consumed = tok.len();
            let mut label = None;
            let trimmed_after = after.trim_start();
            if let Some(lbl_start) = trimmed_after.strip_prefix('|')
                && let Some(close) = lbl_start.find('|')
            {
                let ws = after.len() - trimmed_after.len();
                label = Some(strip_quotes(lbl_start[..close].trim()).to_string());
                consumed += ws + 1 + close + 1;
            }
            return Some((
                consumed,
                ParsedEdge {
                    label,
                    style,
                    arrow_end,
                    arrow_start,
                },
            ));
        }
    }
    None
}

fn find_inline_edge_end(rest: &str, terminators: &[&str]) -> Option<(String, usize, bool)> {
    let mut best: Option<(usize, &str)> = None;
    for &term in terminators {
        let needle = format!(" {term}");
        if let Some(pos) = rest.find(&needle)
            && best.is_none_or(|(b, _)| pos < b)
        {
            best = Some((pos, term));
        }
    }
    let (pos, term) = best?;
    let label = strip_quotes(rest[..pos].trim()).to_string();
    let arrow_end = term.ends_with('>');
    Some((label, pos + 1 + term.len(), arrow_end))
}

fn parse_flowchart_chain(line: &str) -> Option<Vec<(Vec<NodeSpec>, Option<ParsedEdge>)>> {
    let mut result = Vec::new();
    let mut seg_start = 0;
    let mut pending_edge: Option<ParsedEdge> = None;
    let mut in_quote = false;
    let mut depth = 0i32;

    let mut i = 0;
    while i < line.len() {
        let ch = line[i..].chars().next()?;
        if ch == '"' {
            in_quote = !in_quote;
            i += 1;
            continue;
        }
        if !in_quote {
            match ch {
                '[' | '(' | '{' => depth += 1,
                ']' | ')' | '}' if depth > 0 => depth -= 1,
                _ => {}
            }
            if depth == 0
                && let Some((consumed, edge)) = match_arrow_at(&line[i..])
            {
                let chunk = line[seg_start..i].trim();
                if chunk.is_empty() {
                    return None;
                }
                let specs = parse_node_group(chunk)?;
                result.push((specs, pending_edge.take()));
                pending_edge = Some(edge);
                i += consumed;
                seg_start = i;
                continue;
            }
        }
        i += ch.len_utf8();
    }

    let tail = line[seg_start..].trim();
    if tail.is_empty() {
        // Trailing arrow like `A -->` is incomplete (streaming).
        return None;
    }
    let specs = parse_node_group(tail)?;
    result.push((specs, pending_edge));
    Some(result)
}

fn parse_node_group(chunk: &str) -> Option<Vec<NodeSpec>> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut depth = 0i32;
    let mut in_quote = false;
    for (i, c) in chunk.char_indices() {
        match c {
            '"' => in_quote = !in_quote,
            '[' | '(' | '{' if !in_quote => depth += 1,
            ']' | ')' | '}' if !in_quote && depth > 0 => depth -= 1,
            '&' if !in_quote && depth == 0 => {
                parts.push(chunk[start..i].trim());
                start = i + 1;
            }
            _ => {}
        }
    }
    parts.push(chunk[start..].trim());

    let mut specs = Vec::with_capacity(parts.len());
    for part in parts {
        specs.push(parse_node_spec(part)?);
    }
    Some(specs)
}

fn parse_node_spec(raw: &str) -> Option<NodeSpec> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    // Strip optional Mermaid v10 class shorthand `:::className`.
    let s = if let Some(idx) = s.find(":::") {
        s[..idx].trim()
    } else {
        s
    };

    // Find first shape opener.
    let opener_pos = s.find(['[', '(', '{']);
    let Some(pos) = opener_pos else {
        if !is_valid_node_id(s) {
            return None;
        }
        return Some((s.to_string(), None, None));
    };

    let id = s[..pos].trim();
    if !is_valid_node_id(id) {
        return None;
    }
    let rest = &s[pos..];

    const SHAPES: &[(&str, &str, NodeShape)] = &[
        ("([", "])", NodeShape::Stadium),
        ("[[", "]]", NodeShape::Subroutine),
        ("[(", ")]", NodeShape::Cylinder),
        ("((", "))", NodeShape::Circle),
        ("{{", "}}", NodeShape::Hexagon),
        ("[", "]", NodeShape::Rect),
        ("(", ")", NodeShape::Rounded),
        ("{", "}", NodeShape::Diamond),
    ];

    for &(open, close, shape) in SHAPES {
        if rest.starts_with(open) && rest.ends_with(close) && rest.len() >= open.len() + close.len()
        {
            let inner = rest[open.len()..rest.len() - close.len()].trim();
            return Some((id.to_string(), Some(strip_quotes(inner).to_string()), Some(shape)));
        }
    }
    None
}

fn is_valid_node_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

// ---------------------------------------------------------------------------
// State diagram parser
// ---------------------------------------------------------------------------

fn parse_state_diagram(lines: &[String]) -> Option<GraphDiagram> {
    let mut graph = GraphDiagram::new(Direction::TopDown);
    let mut scope_stack: Vec<usize> = Vec::new();
    let mut end_counter = 0usize;

    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "direction")
            && let Some(dir) = parse_direction_word(rest.trim())
        {
            if scope_stack.is_empty() {
                graph.direction = dir;
            }
            continue;
        }
        if strip_prefix_ci(line, "note ").is_some()
            || strip_prefix_ci(line, "classdef ").is_some()
            || strip_prefix_ci(line, "class ").is_some()
        {
            continue;
        }
        if line == "}" {
            scope_stack.pop()?;
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "state ") {
            let rest = rest.trim();
            if let Some(before_brace) = rest.strip_suffix('{') {
                let title = before_brace.trim();
                let sg_title = if let Some(as_pos) = find_as_clause(title) {
                    strip_quotes(title[..as_pos].trim()).to_string()
                } else {
                    strip_quotes(title).to_string()
                };
                let sg_idx = graph.subgraphs.len();
                graph.subgraphs.push(Subgraph { title: sg_title });
                scope_stack.push(sg_idx);
                continue;
            }
            if let Some(as_pos) = find_as_clause(rest) {
                let label = strip_quotes(rest[..as_pos].trim()).to_string();
                let id = rest[as_pos + 4..].trim();
                if is_valid_node_id(id) {
                    graph.upsert_node(
                        id,
                        Some(label),
                        Some(NodeShape::Rounded),
                        scope_stack.last().copied(),
                    );
                    continue;
                }
            }
            return None;
        }

        let cur_sg = scope_stack.last().copied();
        if let Some(arrow_pos) = line.find("-->") {
            let lhs = line[..arrow_pos].trim();
            let rhs_all = line[arrow_pos + 3..].trim();
            let (rhs, label) = match rhs_all.split_once(':') {
                Some((r, l)) => (r.trim(), Some(l.trim().to_string())),
                None => (rhs_all, None),
            };
            if lhs.is_empty() || rhs.is_empty() {
                return None;
            }
            let from = if lhs == "[*]" {
                graph.upsert_node("__start__", Some(String::new()), Some(NodeShape::StateStart), cur_sg)
            } else if is_valid_node_id(lhs) {
                graph.upsert_node(lhs, None, Some(NodeShape::Rounded), cur_sg)
            } else {
                return None;
            };
            let to = if rhs == "[*]" {
                let end_id = format!("__end_{end_counter}__");
                end_counter += 1;
                graph.upsert_node(&end_id, Some(String::new()), Some(NodeShape::StateEnd), cur_sg)
            } else if is_valid_node_id(rhs) {
                graph.upsert_node(rhs, None, Some(NodeShape::Rounded), cur_sg)
            } else {
                return None;
            };
            graph.edges.push(GraphEdge {
                from,
                to,
                label: label.filter(|l| !l.is_empty()),
                style: EdgeStyle::Solid,
                arrow_end: true,
                arrow_start: false,
            });
            continue;
        }

        if let Some((id, desc)) = line.split_once(':') {
            let id = id.trim();
            if is_valid_node_id(id) {
                graph.upsert_node(id, Some(format!("{id}\n{}", desc.trim())), Some(NodeShape::Rounded), cur_sg);
                continue;
            }
        }

        if is_valid_node_id(line) {
            graph.upsert_node(line, None, Some(NodeShape::Rounded), cur_sg);
            continue;
        }

        return None;
    }

    if !scope_stack.is_empty() || graph.nodes.is_empty() {
        return None;
    }
    Some(graph)
}

fn find_as_clause(s: &str) -> Option<usize> {
    let lower = s.to_ascii_lowercase();
    lower.find(" as ")
}

// ---------------------------------------------------------------------------
// Layered graph layout & SVG renderer (shared by Flowchart & State Diagram)
// ---------------------------------------------------------------------------

struct NodeBox {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    lines: Vec<String>,
}

fn measure_node(node: &GraphNode) -> (f32, f32, Vec<String>) {
    match node.shape {
        NodeShape::StateStart => (18.0, 18.0, Vec::new()),
        NodeShape::StateEnd => (24.0, 24.0, Vec::new()),
        _ => {
            let lines = split_label_lines(&node.label);
            let font_size = 13.0;
            let line_h = 18.0;
            let max_w = lines
                .iter()
                .map(|l| approx_text_width(l, font_size))
                .fold(0.0_f32, f32::max);
            let mut w = (max_w + 32.0).max(76.0);
            let mut h = (lines.len() as f32 * line_h + 20.0).max(40.0);
            match node.shape {
                NodeShape::Diamond => {
                    w = (w * 1.38).max(86.0);
                    h = (h * 1.48).max(62.0);
                }
                NodeShape::Circle => {
                    let d = w.max(h).max(52.0);
                    w = d;
                    h = d;
                }
                NodeShape::Hexagon => {
                    w += 24.0;
                }
                NodeShape::Subroutine => {
                    w += 18.0;
                }
                NodeShape::Cylinder => {
                    h += 14.0;
                }
                _ => {}
            }
            (w, h, lines)
        }
    }
}

fn assign_layers(n: usize, edges: &[GraphEdge]) -> (Vec<usize>, HashSet<usize>) {
    // DFS to classify back-edges so cycles never loop layout.
    let mut adj: Vec<Vec<(usize, usize)>> = vec![Vec::new(); n];
    for (ei, e) in edges.iter().enumerate() {
        adj[e.from].push((e.to, ei));
    }
    let mut color = vec![0u8; n]; // 0 = white, 1 = gray, 2 = black
    let mut back_edges = HashSet::new();

    fn dfs(
        u: usize,
        adj: &[Vec<(usize, usize)>],
        color: &mut [u8],
        back: &mut HashSet<usize>,
    ) {
        color[u] = 1;
        for &(v, ei) in &adj[u] {
            if color[v] == 1 || u == v {
                back.insert(ei);
            } else if color[v] == 0 {
                dfs(v, adj, color, back);
            }
        }
        color[u] = 2;
    }

    for u in 0..n {
        if color[u] == 0 {
            dfs(u, &adj, &mut color, &mut back_edges);
        }
    }

    // Longest-path layer assignment on the DAG formed by non-back-edges.
    let mut indeg = vec![0usize; n];
    let mut dag_adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (ei, e) in edges.iter().enumerate() {
        if !back_edges.contains(&ei) {
            dag_adj[e.from].push(e.to);
            indeg[e.to] += 1;
        }
    }
    let mut rank = vec![0usize; n];
    let mut queue: Vec<usize> = (0..n).filter(|&u| indeg[u] == 0).collect();
    let mut head = 0;
    while head < queue.len() {
        let u = queue[head];
        head += 1;
        for &v in &dag_adj[u] {
            if rank[u] + 1 > rank[v] {
                rank[v] = rank[u] + 1;
            }
            indeg[v] -= 1;
            if indeg[v] == 0 {
                queue.push(v);
            }
        }
    }
    (rank, back_edges)
}

fn render_graph_svg(graph: &GraphDiagram, theme: &Theme) -> String {
    let n = graph.nodes.len();
    let (ranks, back_edges) = assign_layers(n, &graph.edges);
    let max_rank = ranks.iter().copied().max().unwrap_or(0);

    let mut layers: Vec<Vec<usize>> = vec![Vec::new(); max_rank + 1];
    for (i, &r) in ranks.iter().enumerate() {
        layers[r].push(i);
    }

    // One forward barycenter pass to reduce edge crossings.
    let mut pos_in_layer = vec![0usize; n];
    for layer in &layers {
        for (p, &u) in layer.iter().enumerate() {
            pos_in_layer[u] = p;
        }
    }
    for r in 1..layers.len() {
        let mut keyed: Vec<(f32, usize)> = layers[r]
            .iter()
            .map(|&v| {
                let mut sum = 0.0;
                let mut cnt = 0.0;
                for (ei, e) in graph.edges.iter().enumerate() {
                    if !back_edges.contains(&ei) && e.to == v && ranks[e.from] < r {
                        sum += pos_in_layer[e.from] as f32;
                        cnt += 1.0;
                    }
                }
                let key = if cnt > 0.0 {
                    sum / cnt
                } else {
                    pos_in_layer[v] as f32
                };
                (key, v)
            })
            .collect();
        keyed.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        layers[r] = keyed.into_iter().map(|(_, v)| v).collect();
        for (p, &u) in layers[r].iter().enumerate() {
            pos_in_layer[u] = p;
        }
    }

    let measured: Vec<(f32, f32, Vec<String>)> = graph.nodes.iter().map(measure_node).collect();
    let horizontal = matches!(graph.direction, Direction::LeftRight | Direction::RightLeft);
    let reversed = matches!(graph.direction, Direction::BottomUp | Direction::RightLeft);

    let node_gap = if horizontal { 34.0 } else { 42.0 };
    let rank_gap = if horizontal { 68.0 } else { 58.0 };
    let pad = if graph.subgraphs.is_empty() { 32.0 } else { 48.0 };

    // Calculate primary (layer axis) and secondary (within-layer axis) spans.
    let layer_primary_sizes: Vec<f32> = layers
        .iter()
        .map(|layer| {
            layer
                .iter()
                .map(|&i| if horizontal { measured[i].0 } else { measured[i].1 })
                .fold(0.0_f32, f32::max)
        })
        .collect();
    let layer_secondary_sizes: Vec<f32> = layers
        .iter()
        .map(|layer| {
            let sum: f32 = layer
                .iter()
                .map(|&i| if horizontal { measured[i].1 } else { measured[i].0 })
                .sum();
            sum + node_gap * layer.len().saturating_sub(1) as f32
        })
        .collect();

    let max_secondary = layer_secondary_sizes.iter().copied().fold(0.0_f32, f32::max);
    let total_primary = layer_primary_sizes.iter().sum::<f32>()
        + rank_gap * layers.len().saturating_sub(1) as f32;

    let mut boxes: Vec<NodeBox> = Vec::with_capacity(n);
    for (w, h, lines) in measured {
        boxes.push(NodeBox {
            x: 0.0,
            y: 0.0,
            w,
            h,
            lines,
        });
    }

    let mut cursor = pad;
    let layer_order: Vec<usize> = if reversed {
        (0..layers.len()).rev().collect()
    } else {
        (0..layers.len()).collect()
    };

    for r in layer_order {
        let lp = layer_primary_sizes[r];
        let ls = layer_secondary_sizes[r];
        let mut sec_cursor = pad + (max_secondary - ls) / 2.0;
        for &idx in &layers[r] {
            let b = &mut boxes[idx];
            if horizontal {
                b.x = cursor + (lp - b.w) / 2.0;
                b.y = sec_cursor;
                sec_cursor += b.h + node_gap;
            } else {
                b.x = sec_cursor;
                b.y = cursor + (lp - b.h) / 2.0;
                sec_cursor += b.w + node_gap;
            }
        }
        cursor += lp + rank_gap;
    }

    // Reserve extra room for back-edges looping outside the main layout.
    let extra_margin = if back_edges.is_empty() { 0.0 } else { 36.0 };
    let (mut canvas_w, mut canvas_h) = if horizontal {
        (total_primary + pad * 2.0, max_secondary + pad * 2.0 + extra_margin)
    } else {
        (max_secondary + pad * 2.0 + extra_margin, total_primary + pad * 2.0)
    };
    canvas_w = canvas_w.max(160.0);
    canvas_h = canvas_h.max(96.0);

    let mut body = String::new();

    // Subgraph background frames
    for (sg_idx, sg) in graph.subgraphs.iter().enumerate() {
        let members: Vec<&NodeBox> = graph
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, node)| node.subgraph == Some(sg_idx))
            .map(|(i, _)| &boxes[i])
            .collect();
        if members.is_empty() {
            continue;
        }
        let min_x = members.iter().map(|b| b.x).fold(f32::MAX, f32::min) - 18.0;
        let min_y = members.iter().map(|b| b.y).fold(f32::MAX, f32::min) - 34.0;
        let max_x = members.iter().map(|b| b.x + b.w).fold(f32::MIN, f32::max) + 18.0;
        let max_y = members.iter().map(|b| b.y + b.h).fold(f32::MIN, f32::max) + 16.0;
        body.push_str(&format!(
            r#"<rect x="{min_x:.1}" y="{min_y:.1}" width="{:.1}" height="{:.1}" rx="10" fill="{}" stroke="{}" stroke-width="1.2" stroke-dasharray="4 3"/>"#,
            max_x - min_x,
            max_y - min_y,
            theme.subgraph_fill,
            theme.subgraph_stroke,
        ));
        if !sg.title.is_empty() {
            body.push_str(&format!(
                r#"<text x="{:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="11.5" font-weight="600" fill="{}">{}</text>"#,
                min_x + 12.0,
                min_y + 18.0,
                theme.muted,
                escape_xml(&sg.title),
            ));
        }
    }

    // Edges
    let mut edge_labels = String::new();
    let max_node_right = boxes.iter().map(|b| b.x + b.w).fold(0.0_f32, f32::max);
    let max_node_bottom = boxes.iter().map(|b| b.y + b.h).fold(0.0_f32, f32::max);
    let mut back_idx = 0usize;

    for (ei, e) in graph.edges.iter().enumerate() {
        let a = &boxes[e.from];
        let b = &boxes[e.to];
        let stroke_w = match e.style {
            EdgeStyle::Thick => 2.6,
            _ => 1.5,
        };
        let dash = match e.style {
            EdgeStyle::Dotted => r#" stroke-dasharray="5 4""#,
            _ => "",
        };

        let (path_d, lx, ly, end_tip, end_dir, start_tip, start_dir) = if back_edges.contains(&ei) {
            back_idx += 1;
            let offset = 20.0 + (back_idx as f32 - 1.0) * 14.0;
            if e.from == e.to {
                // Self-loop
                let sx = a.x + a.w;
                let sy = a.y + a.h * 0.35;
                let tx = a.x + a.w;
                let ty = a.y + a.h * 0.72;
                let cx = sx + 38.0;
                (
                    format!("M {sx:.1} {sy:.1} C {cx:.1} {:.1}, {cx:.1} {:.1}, {tx:.1} {ty:.1}", sy - 16.0, ty + 16.0),
                    cx - 4.0,
                    a.y + a.h * 0.5,
                    (tx, ty),
                    (-1.0, 0.0),
                    (sx, sy),
                    (-1.0, 0.0),
                )
            } else if horizontal {
                let sx = a.x + a.w * 0.5;
                let sy = a.y + a.h;
                let tx = b.x + b.w * 0.5;
                let ty = b.y + b.h;
                let bend_y = max_node_bottom + offset;
                (
                    format!("M {sx:.1} {sy:.1} C {sx:.1} {bend_y:.1}, {tx:.1} {bend_y:.1}, {tx:.1} {ty:.1}"),
                    (sx + tx) * 0.5,
                    bend_y - 10.0,
                    (tx, ty),
                    (0.0, -1.0),
                    (sx, sy),
                    (0.0, -1.0),
                )
            } else {
                let sx = a.x + a.w;
                let sy = a.y + a.h * 0.5;
                let tx = b.x + b.w;
                let ty = b.y + b.h * 0.5;
                let bend_x = max_node_right + offset;
                (
                    format!("M {sx:.1} {sy:.1} C {bend_x:.1} {sy:.1}, {bend_x:.1} {ty:.1}, {tx:.1} {ty:.1}"),
                    bend_x - 6.0,
                    (sy + ty) * 0.5,
                    (tx, ty),
                    (-1.0, 0.0),
                    (sx, sy),
                    (-1.0, 0.0),
                )
            }
        } else if horizontal {
            let (sx, tx, dir) = if a.x <= b.x {
                (a.x + a.w, b.x, 1.0_f32)
            } else {
                (a.x, b.x + b.w, -1.0_f32)
            };
            let sy = a.y + a.h * 0.5;
            let ty = b.y + b.h * 0.5;
            let mid_x = (sx + tx) * 0.5;
            (
                format!("M {sx:.1} {sy:.1} C {mid_x:.1} {sy:.1}, {mid_x:.1} {ty:.1}, {tx:.1} {ty:.1}"),
                mid_x,
                (sy + ty) * 0.5,
                (tx, ty),
                (dir, 0.0),
                (sx, sy),
                (-dir, 0.0),
            )
        } else {
            let (sy, ty, dir) = if a.y <= b.y {
                (a.y + a.h, b.y, 1.0_f32)
            } else {
                (a.y, b.y + b.h, -1.0_f32)
            };
            let sx = a.x + a.w * 0.5;
            let tx = b.x + b.w * 0.5;
            let mid_y = (sy + ty) * 0.5;
            (
                format!("M {sx:.1} {sy:.1} C {sx:.1} {mid_y:.1}, {tx:.1} {mid_y:.1}, {tx:.1} {ty:.1}"),
                (sx + tx) * 0.5,
                mid_y,
                (tx, ty),
                (0.0, dir),
                (sx, sy),
                (0.0, -dir),
            )
        };

        body.push_str(&format!(
            r#"<path d="{path_d}" fill="none" stroke="{}" stroke-width="{stroke_w:.1}"{dash} stroke-linecap="round"/>"#,
            theme.edge
        ));
        if e.arrow_end {
            body.push_str(&arrowhead_polygon(
                end_tip.0,
                end_tip.1,
                end_dir.0,
                end_dir.1,
                8.0,
                4.2,
                theme.edge,
            ));
        }
        if e.arrow_start {
            body.push_str(&arrowhead_polygon(
                start_tip.0,
                start_tip.1,
                start_dir.0,
                start_dir.1,
                8.0,
                4.2,
                theme.edge,
            ));
        }
        if let Some(lbl) = &e.label
            && !lbl.is_empty()
        {
            let lw = approx_text_width(lbl, 11.0) + 12.0;
            let lh = 18.0;
            edge_labels.push_str(&format!(
                r#"<rect x="{:.1}" y="{:.1}" width="{lw:.1}" height="{lh:.1}" rx="4" fill="{}"/>"#,
                lx - lw / 2.0,
                ly - lh / 2.0,
                theme.edge_label_bg,
            ));
            edge_labels.push_str(&format!(
                r#"<text x="{lx:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="11" fill="{}" text-anchor="middle">{}</text>"#,
                ly + 3.8,
                theme.muted,
                escape_xml(lbl),
            ));
        }
    }

    // Nodes
    for (i, node) in graph.nodes.iter().enumerate() {
        let b = &boxes[i];
        let cx = b.x + b.w * 0.5;
        let cy = b.y + b.h * 0.5;
        match node.shape {
            NodeShape::StateStart => {
                body.push_str(&format!(
                    r#"<circle cx="{cx:.1}" cy="{cy:.1}" r="8" fill="{}"/>"#,
                    theme.start_fill
                ));
            }
            NodeShape::StateEnd => {
                body.push_str(&format!(
                    r#"<circle cx="{cx:.1}" cy="{cy:.1}" r="10.5" fill="none" stroke="{}" stroke-width="1.6"/>"#,
                    theme.start_fill
                ));
                body.push_str(&format!(
                    r#"<circle cx="{cx:.1}" cy="{cy:.1}" r="6" fill="{}"/>"#,
                    theme.start_fill
                ));
            }
            NodeShape::Rect => {
                body.push_str(&format!(
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="4" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    b.x, b.y, b.w, b.h, theme.node_fill, theme.node_stroke
                ));
            }
            NodeShape::Rounded => {
                body.push_str(&format!(
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="10" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    b.x, b.y, b.w, b.h, theme.node_fill, theme.node_stroke
                ));
            }
            NodeShape::Stadium => {
                let r = b.h * 0.5;
                body.push_str(&format!(
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="{r:.1}" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    b.x, b.y, b.w, b.h, theme.node_fill, theme.node_stroke
                ));
            }
            NodeShape::Subroutine => {
                body.push_str(&format!(
                    r#"<rect x="{:.1}" y="{:.1}" width="{:.1}" height="{:.1}" rx="3" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    b.x, b.y, b.w, b.h, theme.node_fill, theme.node_stroke
                ));
                body.push_str(&format!(
                    r#"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{}" stroke-width="1.2"/>"#,
                    b.x + 8.0, b.y, b.x + 8.0, b.y + b.h, theme.node_stroke
                ));
                body.push_str(&format!(
                    r#"<line x1="{:.1}" y1="{:.1}" x2="{:.1}" y2="{:.1}" stroke="{}" stroke-width="1.2"/>"#,
                    b.x + b.w - 8.0, b.y, b.x + b.w - 8.0, b.y + b.h, theme.node_stroke
                ));
            }
            NodeShape::Cylinder => {
                let rx = b.w * 0.5;
                let ry = 8.0_f32.min(b.h * 0.22);
                let top_y = b.y + ry;
                let bot_y = b.y + b.h - ry;
                body.push_str(&format!(
                    r#"<path d="M {:.1} {top_y:.1} A {rx:.1} {ry:.1} 0 0 1 {:.1} {top_y:.1} L {:.1} {bot_y:.1} A {rx:.1} {ry:.1} 0 0 1 {:.1} {bot_y:.1} Z" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    b.x, b.x + b.w, b.x + b.w, b.x, theme.node_fill, theme.node_stroke
                ));
                body.push_str(&format!(
                    r#"<ellipse cx="{cx:.1}" cy="{top_y:.1}" rx="{rx:.1}" ry="{ry:.1}" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    theme.node_fill, theme.node_stroke
                ));
            }
            NodeShape::Circle => {
                let r = b.w.min(b.h) * 0.5;
                body.push_str(&format!(
                    r#"<circle cx="{cx:.1}" cy="{cy:.1}" r="{r:.1}" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    theme.node_fill, theme.node_stroke
                ));
            }
            NodeShape::Diamond => {
                body.push_str(&format!(
                    r#"<polygon points="{cx:.1},{:.1} {:.1},{cy:.1} {cx:.1},{:.1} {:.1},{cy:.1}" fill="{}" stroke="{}" stroke-width="1.4" stroke-linejoin="round"/>"#,
                    b.y, b.x + b.w, b.y + b.h, b.x, theme.node_fill, theme.node_stroke
                ));
            }
            NodeShape::Hexagon => {
                let inset = 14.0;
                body.push_str(&format!(
                    r#"<polygon points="{:.1},{:.1} {:.1},{:.1} {:.1},{cy:.1} {:.1},{:.1} {:.1},{:.1} {:.1},{cy:.1}" fill="{}" stroke="{}" stroke-width="1.4" stroke-linejoin="round"/>"#,
                    b.x + inset, b.y,
                    b.x + b.w - inset, b.y,
                    b.x + b.w,
                    b.x + b.w - inset, b.y + b.h,
                    b.x + inset, b.y + b.h,
                    b.x,
                    theme.node_fill, theme.node_stroke
                ));
            }
        }
        if !b.lines.is_empty() {
            let text_cy = if node.shape == NodeShape::Cylinder {
                cy + 4.0
            } else {
                cy
            };
            body.push_str(&svg_text_lines(
                cx,
                text_cy,
                &b.lines,
                13.0,
                18.0,
                theme.text,
                "500",
                "middle",
            ));
        }
    }

    body.push_str(&edge_labels);

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{canvas_w:.0}" height="{canvas_h:.0}" viewBox="0 0 {canvas_w:.0} {canvas_h:.0}"><rect width="{canvas_w:.0}" height="{canvas_h:.0}" rx="8" fill="{}"/>{body}</svg>"#,
        theme.bg
    )
}

// ---------------------------------------------------------------------------
// Sequence diagram parser & renderer
// ---------------------------------------------------------------------------

struct Participant {
    label: String,
    is_actor: bool,
}

#[derive(Clone, Copy)]
enum SeqArrow {
    Solid,
    Dotted,
    SolidOpen,
    DottedOpen,
    Cross,
    DottedCross,
}

enum SeqItem {
    Message {
        from: usize,
        to: usize,
        label: String,
        arrow: SeqArrow,
        activate_to: bool,
        deactivate_from: bool,
    },
    Note {
        from: usize,
        to: usize,
        side: NoteSide,
        text: String,
    },
    Activate(usize),
    Deactivate(usize),
    BlockStart {
        kind: String,
        label: String,
    },
    BlockDivider {
        label: String,
    },
    BlockEnd,
}

#[derive(Clone, Copy)]
enum NoteSide {
    Left,
    Right,
    Over,
}

struct SequenceDiagram {
    participants: Vec<Participant>,
    part_index: HashMap<String, usize>,
    items: Vec<SeqItem>,
    autonumber: bool,
}

impl SequenceDiagram {
    fn ensure_participant(&mut self, id: &str, label: Option<String>, is_actor: bool) -> usize {
        if let Some(&idx) = self.part_index.get(id) {
            if let Some(lbl) = label {
                self.participants[idx].label = lbl;
            }
            if is_actor {
                self.participants[idx].is_actor = true;
            }
            idx
        } else {
            let idx = self.participants.len();
            self.participants.push(Participant {
                label: label.unwrap_or_else(|| id.to_string()),
                is_actor,
            });
            self.part_index.insert(id.to_string(), idx);
            idx
        }
    }
}

fn parse_sequence(lines: &[String]) -> Option<SequenceDiagram> {
    let mut diag = SequenceDiagram {
        participants: Vec::new(),
        part_index: HashMap::new(),
        items: Vec::new(),
        autonumber: false,
    };
    let mut block_depth = 0usize;

    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("%%") {
            continue;
        }
        if line.eq_ignore_ascii_case("autonumber") {
            diag.autonumber = true;
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "participant ").or_else(|| strip_prefix_ci(line, "actor ")) {
            let is_actor = strip_prefix_ci(line, "actor ").is_some();
            let rest = rest.trim();
            let (id, label) = if let Some(as_pos) = find_as_clause(rest) {
                (rest[..as_pos].trim(), Some(strip_quotes(rest[as_pos + 4..].trim()).to_string()))
            } else {
                (rest, None)
            };
            if id.is_empty() {
                return None;
            }
            diag.ensure_participant(id, label, is_actor);
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "activate ") {
            let idx = diag.ensure_participant(rest.trim(), None, false);
            diag.items.push(SeqItem::Activate(idx));
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "deactivate ") {
            let idx = diag.ensure_participant(rest.trim(), None, false);
            diag.items.push(SeqItem::Deactivate(idx));
            continue;
        }
        if let Some(rest) = strip_prefix_ci(line, "note ") {
            let (target_part, text) = rest.split_once(':')?;
            let target_lower = target_part.trim().to_ascii_lowercase();
            let target_trim = target_part.trim();
            let (side, who) = if let Some(w) = target_lower.strip_prefix("left of ") {
                (NoteSide::Left, &target_trim[target_trim.len() - w.len()..])
            } else if let Some(w) = target_lower.strip_prefix("right of ") {
                (NoteSide::Right, &target_trim[target_trim.len() - w.len()..])
            } else if let Some(w) = target_lower.strip_prefix("over ") {
                (NoteSide::Over, &target_trim[target_trim.len() - w.len()..])
            } else {
                return None;
            };
            let (from, to) = match who.split_once(',') {
                Some((a, b)) => (
                    diag.ensure_participant(a.trim(), None, false),
                    diag.ensure_participant(b.trim(), None, false),
                ),
                None => {
                    let i = diag.ensure_participant(who.trim(), None, false);
                    (i, i)
                }
            };
            diag.items.push(SeqItem::Note {
                from,
                to,
                side,
                text: text.trim().to_string(),
            });
            continue;
        }
        if let Some((kind, label)) = parse_seq_block_start(line) {
            block_depth += 1;
            diag.items.push(SeqItem::BlockStart { kind, label });
            continue;
        }
        if let Some(label) = strip_prefix_ci(line, "else")
            .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
            .or_else(|| {
                strip_prefix_ci(line, "and")
                    .filter(|r| r.is_empty() || r.starts_with(char::is_whitespace))
            })
        {
            if block_depth == 0 {
                return None;
            }
            diag.items.push(SeqItem::BlockDivider {
                label: label.trim().to_string(),
            });
            continue;
        }
        if line.eq_ignore_ascii_case("end") {
            if block_depth == 0 {
                return None;
            }
            block_depth -= 1;
            diag.items.push(SeqItem::BlockEnd);
            continue;
        }
        if let Some(msg) = parse_seq_message(line, &mut diag) {
            diag.items.push(msg);
            continue;
        }
        return None;
    }

    if block_depth != 0 || (diag.participants.is_empty() && diag.items.is_empty()) {
        return None;
    }
    Some(diag)
}

fn parse_seq_block_start(line: &str) -> Option<(String, String)> {
    for kw in ["loop", "alt", "opt", "par", "critical", "break", "rect"] {
        if let Some(rest) = strip_prefix_ci(line, kw)
            && (rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            return Some((kw.to_string(), rest.trim().to_string()));
        }
    }
    None
}

fn parse_seq_message(line: &str, diag: &mut SequenceDiagram) -> Option<SeqItem> {
    const ARROWS: &[(&str, SeqArrow)] = &[
        ("-->>", SeqArrow::Dotted),
        ("->>", SeqArrow::Solid),
        ("--x", SeqArrow::DottedCross),
        ("-x", SeqArrow::Cross),
        ("--)", SeqArrow::DottedOpen),
        ("-)", SeqArrow::SolidOpen),
        ("-->", SeqArrow::Dotted),
        ("->", SeqArrow::Solid),
    ];

    let (head, label) = match line.split_once(':') {
        Some((h, l)) => (h.trim(), l.trim().to_string()),
        None => return None,
    };

    for &(tok, arrow) in ARROWS {
        if let Some(pos) = head.find(tok) {
            let from_id = head[..pos].trim();
            let mut to_part = head[pos + tok.len()..].trim();
            let mut activate_to = false;
            let mut deactivate_from = false;
            if let Some(rest) = to_part.strip_prefix('+') {
                activate_to = true;
                to_part = rest.trim();
            } else if let Some(rest) = to_part.strip_prefix('-') {
                deactivate_from = true;
                to_part = rest.trim();
            }
            if from_id.is_empty() || to_part.is_empty() {
                return None;
            }
            let from = diag.ensure_participant(from_id, None, false);
            let to = diag.ensure_participant(to_part, None, false);
            return Some(SeqItem::Message {
                from,
                to,
                label,
                arrow,
                activate_to,
                deactivate_from,
            });
        }
    }
    None
}

fn render_sequence_svg(diag: &SequenceDiagram, theme: &Theme) -> String {
    let p_count = diag.participants.len();
    let pad_x = 36.0;
    let pad_y = 26.0;
    let head_h = 44.0;
    let actor_extra = if diag.participants.iter().any(|p| p.is_actor) { 16.0 } else { 0.0 };
    let top_h = head_h + actor_extra;

    let p_widths: Vec<f32> = diag
        .participants
        .iter()
        .map(|p| (approx_text_width(&p.label, 13.0) + 32.0).max(96.0))
        .collect();

    // Base spacing between participant centers.
    let mut spacing = 160.0_f32;
    for i in 0..p_count.saturating_sub(1) {
        let min_gap = (p_widths[i] + p_widths[i + 1]) * 0.5 + 32.0;
        spacing = spacing.max(min_gap);
    }
    for item in &diag.items {
        if let SeqItem::Message { from, to, label, .. } = item {
            let span = (*from as isize - *to as isize).unsigned_abs().max(1) as f32;
            let needed = (approx_text_width(label, 12.0) + 48.0) / span;
            spacing = spacing.max(needed);
        }
    }

    let first_cx = pad_x + p_widths.first().copied().unwrap_or(96.0) * 0.5;
    let xs: Vec<f32> = (0..p_count).map(|i| first_cx + i as f32 * spacing).collect();

    // Precompute vertical row height.
    let mut y = pad_y + top_h + 24.0;
    let mut msg_num = 0usize;
    let mut body = String::new();
    let mut overlays = String::new();
    let mut activations: Vec<Vec<f32>> = vec![Vec::new(); p_count];
    let mut active_rects: Vec<(usize, f32, f32)> = Vec::new();
    let mut block_stack: Vec<(f32, String, String)> = Vec::new();

    for item in &diag.items {
        match item {
            SeqItem::Activate(p) => activations[*p].push(y),
            SeqItem::Deactivate(p) => {
                if let Some(start_y) = activations[*p].pop() {
                    active_rects.push((*p, start_y, y));
                }
            }
            SeqItem::BlockStart { kind, label } => {
                block_stack.push((y, kind.clone(), label.clone()));
                y += 28.0;
            }
            SeqItem::BlockDivider { label } => {
                let left = xs.first().copied().unwrap_or(pad_x) - 52.0;
                let right = xs.last().copied().unwrap_or(pad_x + 120.0) + 52.0;
                overlays.push_str(&format!(
                    r#"<line x1="{left:.1}" y1="{y:.1}" x2="{right:.1}" y2="{y:.1}" stroke="{}" stroke-width="1.1" stroke-dasharray="4 3"/>"#,
                    theme.subgraph_stroke
                ));
                if !label.is_empty() {
                    overlays.push_str(&format!(
                        r#"<text x="{:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="11" fill="{}">[{}]</text>"#,
                        left + 10.0,
                        y + 15.0,
                        theme.muted,
                        escape_xml(label)
                    ));
                }
                y += 24.0;
            }
            SeqItem::BlockEnd => {
                if let Some((start_y, kind, label)) = block_stack.pop() {
                    let left = xs.first().copied().unwrap_or(pad_x) - 52.0 - block_stack.len() as f32 * 8.0;
                    let right = xs.last().copied().unwrap_or(pad_x + 120.0) + 52.0 + block_stack.len() as f32 * 8.0;
                    let h = y - start_y + 8.0;
                    body.push_str(&format!(
                        r#"<rect x="{left:.1}" y="{start_y:.1}" width="{:.1}" height="{h:.1}" rx="4" fill="{}" fill-opacity="0.45" stroke="{}" stroke-width="1.2"/>"#,
                        right - left,
                        theme.block_fill,
                        theme.subgraph_stroke
                    ));
                    let tab_w = (approx_text_width(&kind, 11.0) + 18.0).max(40.0);
                    body.push_str(&format!(
                        r#"<rect x="{left:.1}" y="{start_y:.1}" width="{tab_w:.1}" height="19" rx="3" fill="{}" stroke="{}" stroke-width="1"/>"#,
                        theme.node_fill, theme.subgraph_stroke
                    ));
                    body.push_str(&format!(
                        r#"<text x="{:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="10.5" font-weight="600" fill="{}" text-anchor="middle">{}</text>"#,
                        left + tab_w * 0.5,
                        start_y + 13.0,
                        theme.text,
                        escape_xml(&kind)
                    ));
                    if !label.is_empty() {
                        body.push_str(&format!(
                            r#"<text x="{:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="11" fill="{}">{}</text>"#,
                            left + tab_w + 10.0,
                            start_y + 13.5,
                            theme.muted,
                            escape_xml(&label)
                        ));
                    }
                    y += 16.0;
                }
            }
            SeqItem::Note { from, to, side, text } => {
                let lines = split_label_lines(text);
                let nw = lines
                    .iter()
                    .map(|l| approx_text_width(l, 11.5))
                    .fold(80.0_f32, f32::max)
                    + 22.0;
                let nh = lines.len() as f32 * 16.0 + 14.0;
                let nx = match side {
                    NoteSide::Left => xs[*from] - nw - 16.0,
                    NoteSide::Right => xs[*from] + 16.0,
                    NoteSide::Over => (xs[*from] + xs[*to]) * 0.5 - nw * 0.5,
                };
                overlays.push_str(&format!(
                    r#"<rect x="{nx:.1}" y="{y:.1}" width="{nw:.1}" height="{nh:.1}" rx="4" fill="{}" stroke="{}" stroke-width="1.1"/>"#,
                    theme.note_fill, theme.note_stroke
                ));
                overlays.push_str(&svg_text_lines(
                    nx + nw * 0.5,
                    y + nh * 0.5,
                    &lines,
                    11.5,
                    16.0,
                    theme.text,
                    "400",
                    "middle",
                ));
                y += nh + 16.0;
            }
            SeqItem::Message {
                from,
                to,
                label,
                arrow,
                activate_to,
                deactivate_from,
            } => {
                msg_num += 1;
                let display_label = if diag.autonumber {
                    format!("{msg_num}. {label}")
                } else {
                    label.clone()
                };
                let (dash, filled, open, cross) = match arrow {
                    SeqArrow::Solid => ("", true, false, false),
                    SeqArrow::Dotted => (r#" stroke-dasharray="5 4""#, true, false, false),
                    SeqArrow::SolidOpen => ("", false, true, false),
                    SeqArrow::DottedOpen => (r#" stroke-dasharray="5 4""#, false, true, false),
                    SeqArrow::Cross => ("", false, false, true),
                    SeqArrow::DottedCross => (r#" stroke-dasharray="5 4""#, false, false, true),
                };

                if from == to {
                    let x = xs[*from];
                    let loop_w = 42.0;
                    let msg_y = y + 14.0;
                    overlays.push_str(&format!(
                        r#"<path d="M {x:.1} {msg_y:.1} L {:.1} {msg_y:.1} L {:.1} {:.1} L {x:.1} {:.1}" fill="none" stroke="{}" stroke-width="1.4"{dash}/>"#,
                        x + loop_w,
                        x + loop_w,
                        msg_y + 24.0,
                        msg_y + 24.0,
                        theme.edge
                    ));
                    overlays.push_str(&arrowhead_polygon(x, msg_y + 24.0, -1.0, 0.0, 7.5, 4.0, theme.edge));
                    overlays.push_str(&format!(
                        r#"<text x="{:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="11.5" fill="{}">{}</text>"#,
                        x + 6.0,
                        msg_y - 5.0,
                        theme.text,
                        escape_xml(&display_label)
                    ));
                    y += 52.0;
                } else {
                    let sx = xs[*from];
                    let tx = xs[*to];
                    let dir = if tx >= sx { 1.0 } else { -1.0 };
                    let msg_y = y + 20.0;
                    overlays.push_str(&format!(
                        r#"<line x1="{sx:.1}" y1="{msg_y:.1}" x2="{tx:.1}" y2="{msg_y:.1}" stroke="{}" stroke-width="1.5"{dash}/>"#,
                        theme.edge
                    ));
                    if filled {
                        overlays.push_str(&arrowhead_polygon(tx, msg_y, dir, 0.0, 8.0, 4.2, theme.edge));
                    } else if open {
                        overlays.push_str(&open_arrowhead(tx, msg_y, dir, 0.0, 8.0, 4.2, theme.edge));
                    } else if cross {
                        overlays.push_str(&format!(
                            r#"<path d="M {:.1} {:.1} L {:.1} {:.1} M {:.1} {:.1} L {:.1} {:.1}" stroke="{}" stroke-width="1.6"/>"#,
                            tx - 5.0, msg_y - 5.0, tx + 5.0, msg_y + 5.0,
                            tx - 5.0, msg_y + 5.0, tx + 5.0, msg_y - 5.0,
                            theme.edge
                        ));
                    }
                    let mid_x = (sx + tx) * 0.5;
                    overlays.push_str(&format!(
                        r#"<text x="{mid_x:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="12" fill="{}" text-anchor="middle">{}</text>"#,
                        msg_y - 7.0,
                        theme.text,
                        escape_xml(&display_label)
                    ));
                    if *deactivate_from
                        && let Some(start_y) = activations[*from].pop()
                    {
                        active_rects.push((*from, start_y, msg_y));
                    }
                    if *activate_to {
                        activations[*to].push(msg_y);
                    }
                    y += 42.0;
                }
            }
        }
    }

    for (p, stack) in activations.into_iter().enumerate() {
        for start_y in stack {
            active_rects.push((p, start_y, y));
        }
    }

    let lifeline_top = pad_y + top_h;
    let lifeline_bottom = y + 10.0;
    let canvas_w = xs.last().copied().unwrap_or(100.0)
        + p_widths.last().copied().unwrap_or(96.0) * 0.5
        + pad_x
        + 24.0;
    let canvas_h = lifeline_bottom + head_h + pad_y + actor_extra * 0.5;

    let mut svg_body = String::new();
    // Block frames behind lifelines
    svg_body.push_str(&body);
    // Lifelines
    for &x in &xs {
        svg_body.push_str(&format!(
            r#"<line x1="{x:.1}" y1="{lifeline_top:.1}" x2="{x:.1}" y2="{lifeline_bottom:.1}" stroke="{}" stroke-width="1.2" stroke-dasharray="4 4"/>"#,
            theme.subgraph_stroke
        ));
    }
    // Activation bars
    for (p, sy, ey) in active_rects {
        let x = xs[p] - 5.0;
        let h = (ey - sy).max(8.0);
        svg_body.push_str(&format!(
            r#"<rect x="{x:.1}" y="{sy:.1}" width="10" height="{h:.1}" rx="2" fill="{}" stroke="{}" stroke-width="1"/>"#,
            theme.activation_fill, theme.node_stroke
        ));
    }
    // Participant header & footer boxes
    for (i, p) in diag.participants.iter().enumerate() {
        let cx = xs[i];
        let w = p_widths[i];
        let draw_part = |y_top: f32, out: &mut String| {
            if p.is_actor {
                let hc = y_top + 10.0;
                out.push_str(&format!(
                    r#"<circle cx="{cx:.1}" cy="{hc:.1}" r="7" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    theme.node_fill, theme.node_stroke
                ));
                out.push_str(&format!(
                    r#"<path d="M {cx:.1} {:.1} L {cx:.1} {:.1} M {:.1} {:.1} L {:.1} {:.1} M {cx:.1} {:.1} L {:.1} {:.1} M {cx:.1} {:.1} L {:.1} {:.1}" stroke="{}" stroke-width="1.4" stroke-linecap="round"/>"#,
                    hc + 7.0, hc + 23.0,
                    cx - 10.0, hc + 13.0, cx + 10.0, hc + 13.0,
                    hc + 23.0, cx - 8.0, hc + 33.0,
                    hc + 23.0, cx + 8.0, hc + 33.0,
                    theme.node_stroke
                ));
                out.push_str(&format!(
                    r#"<text x="{cx:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="12.5" font-weight="600" fill="{}" text-anchor="middle">{}</text>"#,
                    hc + 47.0,
                    theme.text,
                    escape_xml(&p.label)
                ));
            } else {
                out.push_str(&format!(
                    r#"<rect x="{:.1}" y="{y_top:.1}" width="{w:.1}" height="{head_h:.1}" rx="6" fill="{}" stroke="{}" stroke-width="1.4"/>"#,
                    cx - w * 0.5,
                    theme.node_fill,
                    theme.node_stroke
                ));
                out.push_str(&format!(
                    r#"<text x="{cx:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="13" font-weight="600" fill="{}" text-anchor="middle">{}</text>"#,
                    y_top + head_h * 0.5 + 4.5,
                    theme.text,
                    escape_xml(&p.label)
                ));
            }
        };
        draw_part(pad_y, &mut svg_body);
        draw_part(lifeline_bottom, &mut svg_body);
    }
    svg_body.push_str(&overlays);

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{canvas_w:.0}" height="{canvas_h:.0}" viewBox="0 0 {canvas_w:.0} {canvas_h:.0}"><rect width="{canvas_w:.0}" height="{canvas_h:.0}" rx="8" fill="{}"/>{svg_body}</svg>"#,
        theme.bg
    )
}

// ---------------------------------------------------------------------------
// Pie chart parser & renderer
// ---------------------------------------------------------------------------

struct PieDiagram {
    title: Option<String>,
    show_data: bool,
    slices: Vec<(String, f32)>,
}

fn is_pie_header(line: &str) -> bool {
    let first = line.split_whitespace().next().unwrap_or("");
    first.eq_ignore_ascii_case("pie")
}

fn parse_pie(lines: &[String]) -> Option<PieDiagram> {
    let header = lines.first()?;
    let rest = header.split_once(char::is_whitespace).map(|(_, r)| r.trim()).unwrap_or("");
    let mut show_data = false;
    let mut title = None;
    let mut rem = rest;
    if let Some(after) = strip_prefix_ci(rem, "showdata")
        && (after.is_empty() || after.starts_with(char::is_whitespace))
    {
        show_data = true;
        rem = after.trim();
    }
    if let Some(t) = strip_prefix_ci(rem, "title ") {
        title = Some(t.trim().to_string());
    } else if !rem.is_empty() {
        return None;
    }

    let mut slices = Vec::new();
    for raw in &lines[1..] {
        let line = raw.trim();
        if let Some(t) = strip_prefix_ci(line, "title ") {
            title = Some(t.trim().to_string());
            continue;
        }
        if let Some(rest_q) = line.strip_prefix('"')
            && let Some((label, after_q)) = rest_q.split_once('"')
            && let Some(val_str) = after_q.trim().strip_prefix(':')
        {
            let val: f32 = val_str.trim().parse().ok()?;
            if val <= 0.0 || !val.is_finite() {
                return None;
            }
            slices.push((label.to_string(), val));
            continue;
        }
        return None;
    }

    if slices.is_empty() {
        return None;
    }
    Some(PieDiagram {
        title,
        show_data,
        slices,
    })
}

fn format_pie_value(val: f32) -> String {
    if (val - val.round()).abs() < 1e-4 {
        format!("{val:.0}")
    } else {
        format!("{val:.2}")
    }
}

fn render_pie_svg(diag: &PieDiagram, theme: &Theme) -> String {
    let total: f32 = diag.slices.iter().map(|(_, v)| *v).sum();
    let radius = 84.0_f32;
    let title_h: f32 = if diag.title.is_some() { 34.0 } else { 8.0 };
    let cx = 114.0;
    let cy = title_h + 108.0;

    let legend_x = cx + radius + 36.0;
    let legend_items: Vec<String> = diag
        .slices
        .iter()
        .map(|(lbl, val)| {
            let pct = (*val / total) * 100.0;
            if diag.show_data {
                format!("{lbl} ({}, {pct:.0}%)", format_pie_value(*val))
            } else {
                format!("{lbl} ({pct:.0}%)")
            }
        })
        .collect();
    let max_legend_w = legend_items
        .iter()
        .map(|s| approx_text_width(s, 12.0))
        .fold(90.0_f32, f32::max);
    let legend_h = diag.slices.len() as f32 * 24.0;
    let canvas_w = legend_x + 22.0 + max_legend_w + 26.0;
    let canvas_h = (title_h + 216.0).max(title_h + legend_h + 44.0);

    let mut body = String::new();
    if let Some(title) = &diag.title {
        body.push_str(&format!(
            r#"<text x="{:.1}" y="28" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="14.5" font-weight="600" fill="{}" text-anchor="middle">{}</text>"#,
            canvas_w * 0.5,
            theme.text,
            escape_xml(title)
        ));
    }

    if diag.slices.len() == 1 {
        body.push_str(&format!(
            r#"<circle cx="{cx:.1}" cy="{cy:.1}" r="{radius:.1}" fill="{}" stroke="{}" stroke-width="2"/>"#,
            theme.slices[0], theme.bg
        ));
    } else {
        let mut angle = -PI * 0.5;
        for (i, (_, val)) in diag.slices.iter().enumerate() {
            let sweep = (*val / total) * 2.0 * PI;
            let next_angle = angle + sweep;
            let x1 = cx + radius * angle.cos();
            let y1 = cy + radius * angle.sin();
            let x2 = cx + radius * next_angle.cos();
            let y2 = cy + radius * next_angle.sin();
            let large_arc = if sweep > PI { 1 } else { 0 };
            let color = theme.slices[i % theme.slices.len()];
            body.push_str(&format!(
                r#"<path d="M {cx:.1} {cy:.1} L {x1:.1} {y1:.1} A {radius:.1} {radius:.1} 0 {large_arc} 1 {x2:.1} {y2:.1} Z" fill="{color}" stroke="{}" stroke-width="2"/>"#,
                theme.bg
            ));
            angle = next_angle;
        }
    }

    // Legend
    let mut ly = cy - legend_h * 0.5 + 8.0;
    for (i, text) in legend_items.iter().enumerate() {
        let color = theme.slices[i % theme.slices.len()];
        body.push_str(&format!(
            r#"<rect x="{legend_x:.1}" y="{:.1}" width="12" height="12" rx="3" fill="{color}"/>"#,
            ly - 9.0
        ));
        body.push_str(&format!(
            r#"<text x="{:.1}" y="{:.1}" font-family="Helvetica Neue, Helvetica, Arial, sans-serif" font-size="12" fill="{}">{}</text>"#,
            legend_x + 20.0,
            ly + 1.0,
            theme.text,
            escape_xml(text)
        ));
        ly += 24.0;
    }

    format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" width="{canvas_w:.0}" height="{canvas_h:.0}" viewBox="0 0 {canvas_w:.0} {canvas_h:.0}"><rect width="{canvas_w:.0}" height="{canvas_h:.0}" rx="8" fill="{}"/>{body}</svg>"#,
        theme.bg
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_mermaid_fence_names() {
        assert!(is_mermaid("mermaid"));
        assert!(is_mermaid("Mermaid"));
        assert!(is_mermaid("mmd"));
        assert!(is_mermaid("mermaid title=demo"));
        assert!(!is_mermaid("rust"));
        assert!(!is_mermaid("markdown"));
    }

    #[test]
    fn generates_flowchart_svg_and_rasterizes_png() {
        let src = "flowchart LR\n  A[Start] --> B{Valid?}\n  B -->|yes| C([Done])\n  B -.->|no| A";
        let svg = mermaid_to_svg(src, true).expect("flowchart svg");
        assert!(svg.contains("<svg") && svg.contains("Start") && svg.contains("Valid?"));
        let png = rasterize_svg(&svg, 1200).expect("rasterized png");
        assert!(png.is_file());
        let (w, h) = image::image_dimensions(&png).expect("png dimensions");
        assert!(w > 100 && h > 50 && w <= 1200);
    }

    #[test]
    fn generates_sequence_svg_and_renders_mermaid() {
        let src = "sequenceDiagram\n  participant U as User\n  participant S as Server\n  U->>+S: Request\n  S-->>-U: Response";
        let svg = mermaid_to_svg(src, false).expect("sequence svg");
        assert!(svg.contains("User") && svg.contains("Server") && svg.contains("Request"));
        let png = render_mermaid(src, false).expect("rendered mermaid png");
        assert!(png.is_file());
        let bytes = std::fs::read(&png).expect("read png");
        assert!(bytes.starts_with(b"\x89PNG\r\n\x1a\n"));
    }

    #[test]
    fn generates_state_and_pie_svgs() {
        let state_src = "stateDiagram-v2\n  [*] --> Idle\n  Idle --> Running : start\n  Running --> [*]";
        let state_svg = mermaid_to_svg(state_src, true).expect("state svg");
        assert!(state_svg.contains("Idle") && state_svg.contains("Running"));

        let pie_src = "pie showData\n  title Build Time\n  \"Compile\" : 70\n  \"Link\" : 30";
        let pie_svg = mermaid_to_svg(pie_src, false).expect("pie svg");
        assert!(pie_svg.contains("Build Time") && pie_svg.contains("Compile"));
    }

    #[test]
    fn rejects_incomplete_and_unsupported_diagrams() {
        assert!(mermaid_to_svg("this is not a diagram", true).is_none());
        assert!(mermaid_to_svg("flowchart TD\n  A -->", true).is_none());
        assert!(mermaid_to_svg("flowchart TD\n  subgraph G\n    A --> B", true).is_none());
        assert!(mermaid_to_svg("sequenceDiagram\n  loop Forever\n    A->>B: ping", false).is_none());
        assert!(mermaid_to_svg("pie\n  \"Only\"", false).is_none());
    }

    #[test]
    fn rasterizes_svg_file_with_cache() {
        let path = std::env::temp_dir().join(format!("chat-svg-test-{}.svg", std::process::id()));
        std::fs::write(
            &path,
            r##"<svg xmlns="http://www.w3.org/2000/svg" width="80" height="40"><rect width="80" height="40" fill="#3b82f6"/></svg>"##,
        )
        .unwrap();
        let first = rasterize_svg_file(&path, 800).expect("rasterize file");
        let second = rasterize_svg_file(&path, 800).expect("cached file");
        assert_eq!(first, second);
        let (w, h) = image::image_dimensions(&first).expect("png dimensions");
        assert_eq!((w, h), (160, 80));
        let _ = std::fs::remove_file(&path);
    }
}
