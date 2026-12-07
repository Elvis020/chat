//! The canvas viewer as the browser tab shows it: a page the app makes for a
//! canvas folder, in Chat's own colours and fonts, and the board it lays out
//! from `canvas.json` (served at `?board`).
use crate::canvas::{self, Canvas, Platform};
use crate::theme::{Palette, mono, palette, ui_font, ui_size};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, InteractiveElement, IntoElement, ParentElement,
    Render, StatefulInteractiveElement, Styled, Window, div, px, rgb,
};
use gpui_component::webview::WebView;
use std::{
    borrow::Cow,
    collections::{HashMap, hash_map::DefaultHasher},
    hash::{Hash, Hasher},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use wry::http::{Request, Response, StatusCode, header::CONTENT_TYPE};

const SCHEME: &str = "chat-prototype";

const LOCALHOST_PIN_SCRIPT: &str = r##"(() => {
  if (window.__chatSetPinMode) return;
  let pinMode = false, pinCount = 0;
  let highlight = null;
  const ensureHighlight = () => {
    if (highlight) return highlight;
    highlight = document.createElement("div");
    highlight.setAttribute("data-chat-pin-ui", "1");
    Object.assign(highlight.style, {
      position: "fixed", pointerEvents: "none", zIndex: "2147483646",
      border: "1.5px solid #2563eb", borderRadius: "3px",
      background: "rgba(37, 99, 235, 0.08)", display: "none", boxSizing: "border-box"
    });
    document.documentElement.appendChild(highlight);
    return highlight;
  };
  const selectorOf = (el) => {
    if (!el || !el.tagName) return "el";
    const tag = el.tagName.toLowerCase();
    if (el.id) return `${tag}#${el.id}`;
    const classes = [...(el.classList || [])].filter((c) => c && !c.startsWith("__chat")).slice(0, 2);
    if (classes.length) return `${tag}.${classes.join(".")}`;
    const parent = el.parentElement;
    if (parent) {
      const same = [...parent.children].filter((c) => c.tagName === el.tagName);
      if (same.length > 1) return `${tag}:nth-of-type(${same.indexOf(el) + 1})`;
    }
    return tag;
  };
  const onMove = (e) => {
    if (!pinMode) return;
    const el = document.elementFromPoint(e.clientX, e.clientY);
    if (!el || el.closest?.("[data-chat-pin-ui]")) {
      if (highlight) highlight.style.display = "none";
      return;
    }
    const r = el.getBoundingClientRect();
    const box = ensureHighlight();
    Object.assign(box.style, {
      display: "block", left: r.left + "px", top: r.top + "px",
      width: r.width + "px", height: r.height + "px"
    });
  };
  const onClick = (e) => {
    if (!pinMode) return;
    const el = document.elementFromPoint(e.clientX, e.clientY);
    if (!el || el.closest?.("[data-chat-pin-ui]")) return;
    e.preventDefault();
    e.stopPropagation();
    const r = el.getBoundingClientRect();
    pinCount += 1;
    const badge = document.createElement("div");
    badge.setAttribute("data-chat-pin-ui", "1");
    badge.textContent = String(pinCount);
    Object.assign(badge.style, {
      position: "fixed", zIndex: "2147483647", pointerEvents: "none",
      left: (r.left + r.width) + "px", top: r.top + "px",
      transform: "translate(-50%, -50%)", minWidth: "18px", height: "18px",
      padding: "0 5px", borderRadius: "999px", background: "#2563eb", color: "#fff",
      font: "600 11px/18px -apple-system, system-ui, sans-serif", textAlign: "center",
      boxShadow: "0 2px 6px rgba(0, 0, 0, 0.28)"
    });
    document.documentElement.appendChild(badge);
    const text = (el.innerText || el.getAttribute("aria-label") || el.getAttribute("placeholder") || "")
      .trim().replace(/\s+/g, " ").slice(0, 80);
    const payload = {
      type: "pin",
      selector: selectorOf(el),
      tag: el.tagName.toLowerCase(),
      text,
      rect: { x: Math.round(r.left), y: Math.round(r.top), w: Math.round(r.width), h: Math.round(r.height) }
    };
    try { window.ipc?.postMessage(JSON.stringify(payload)); } catch (_) {}
  };
  window.addEventListener("mousemove", onMove, true);
  window.addEventListener("click", onClick, true);
  window.__chatSetPinMode = (enabled) => {
    pinMode = !!enabled;
    document.documentElement.style.cursor = pinMode ? "crosshair" : "";
    if (!pinMode && highlight) highlight.style.display = "none";
  };
})();"##;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum PreviewKind {
    Canvas { dir: PathBuf },
    Localhost { url: String },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ViewportPreset {
    #[default]
    Desktop,
    Tablet,
    Mobile,
}

impl ViewportPreset {
    pub(super) const ALL: [Self; 3] = [Self::Desktop, Self::Tablet, Self::Mobile];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Tablet => "Tablet",
            Self::Mobile => "Mobile",
        }
    }

    pub(super) fn width(self) -> Option<f32> {
        match self {
            Self::Desktop => None,
            Self::Tablet => Some(768.0),
            Self::Mobile => Some(390.0),
        }
    }
}

#[derive(Debug, Clone, serde::Deserialize, PartialEq)]
pub(super) struct PinRect {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Debug, Clone, serde::Deserialize, PartialEq)]
pub(super) struct PinMessage {
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub selector: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub text: String,
    pub rect: PinRect,
}

impl PinMessage {
    pub(super) fn format_chip(&self) -> String {
        let tag = if self.tag.is_empty() {
            "el"
        } else {
            self.tag.as_str()
        };
        let selector = if self.selector.is_empty() {
            tag
        } else {
            self.selector.as_str()
        };
        let w = self.rect.w.round() as i64;
        let h = self.rect.h.round() as i64;
        let normalized = self.text.split_whitespace().collect::<Vec<_>>().join(" ");
        let snippet: String = normalized.chars().take(60).collect();
        if snippet.is_empty() {
            format!("[Visual Pin · {tag} {selector} ({w}×{h})]")
        } else {
            format!("[Visual Pin · {tag} {selector} ({w}×{h}) \"{snippet}\"]")
        }
    }
}

pub(super) fn parse_ipc_pin(raw: &str) -> Option<PinMessage> {
    let msg: PinMessage = serde_json::from_str(raw).ok()?;
    (msg.kind == "pin").then_some(msg)
}

pub(super) fn is_allowed_localhost_url(url: &str) -> bool {
    let Some(rest) = url
        .strip_prefix("http://127.0.0.1")
        .or_else(|| url.strip_prefix("http://localhost"))
    else {
        return false;
    };
    if rest.is_empty() || rest.starts_with(['/', '?', '#']) {
        return true;
    }
    if let Some(after_colon) = rest.strip_prefix(':') {
        let port_digits = after_colon
            .bytes()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if port_digits == 0 {
            return false;
        }
        let after_port = &after_colon[port_digits..];
        return after_port.is_empty() || after_port.starts_with(['/', '?', '#']);
    }
    false
}

fn canvas_fingerprint(dir: &Path) -> Option<u64> {
    if !dir.is_dir() {
        return None;
    }
    let mut hasher = DefaultHasher::new();
    let mut entries = Vec::new();
    for folder in [dir.to_path_buf(), dir.join("screens")] {
        let Ok(read) = std::fs::read_dir(&folder) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            if let Ok(meta) = entry.metadata()
                && meta.is_file()
            {
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos());
                entries.push((path, meta.len(), modified));
            }
        }
    }
    entries.sort_by(|a, b| a.0.cmp(&b.0));
    entries.hash(&mut hasher);
    Some(hasher.finish())
}

#[derive(Default)]
pub(super) struct PrototypeState {
    views: HashMap<usize, Entity<PrototypeView>>,
    pin_tx: Option<futures::channel::mpsc::UnboundedSender<PinMessage>>,
}

impl PrototypeState {
    pub(super) fn set_pin_sender(&mut self, tx: futures::channel::mpsc::UnboundedSender<PinMessage>) {
        self.pin_tx = Some(tx);
    }
}

const PAGE: &str = include_str!("../canvas/viewer.html");
const SCRIPT: &str = include_str!("../canvas/viewer.js");

/// Chat's look as CSS variables, for pages the app draws itself.
pub(super) fn theme_css(p: &Palette, ui_font: &str, mono: &str, ui_size: f32) -> String {
    let colors = [
        ("background", p.background),
        ("chrome", p.chrome),
        ("panel", p.panel),
        ("border", p.border),
        ("text", p.text),
        ("muted", p.muted),
        ("quiet", p.quiet),
        ("blue", p.blue),
        ("green", p.green),
        ("amber", p.amber),
        ("red", p.red),
        ("hover", p.hover),
        ("selected", p.selected),
        ("popover", p.popover),
        ("popover-border", p.popover_border),
        ("popover-hover", p.popover_hover),
    ];
    let mut css = String::from(":root {\n");
    css.push_str(&format!(
        "  color-scheme: {};\n",
        if p.dark { "dark" } else { "light" }
    ));
    for (name, color) in colors {
        css.push_str(&format!("  --{name}: #{color:06x};\n"));
    }
    let quote = |font: &str| format!("\"{}\"", font.replace('"', ""));
    css.push_str(&format!(
        "  --ui-font: {};\n  --mono-font: {};\n  --ui-size: {ui_size}px;\n}}\n",
        quote(ui_font),
        quote(mono)
    ));
    css
}

fn escape_html(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The viewer page for the canvas in `dir`.
pub(super) fn page(dir: &Path, theme: &str) -> String {
    let title = canvas::load(dir)
        .map(|c| c.name)
        .unwrap_or_else(|_| "Canvas".into());
    PAGE.replace("{{TITLE}}", &escape_html(&title))
        .replace("{{THEME}}", theme)
        .replace("{{SCRIPT}}", SCRIPT)
}

#[derive(serde::Serialize)]
struct FrameOut {
    width: f64,
    height: f64,
}

#[derive(serde::Serialize)]
struct ArtboardOut {
    id: String,
    name: String,
    file: String,
    url: String,
    exists: bool,
    frame: FrameOut,
    x: f64,
    y: f64,
}

#[derive(serde::Serialize)]
struct Board {
    name: String,
    start: Option<String>,
    artboards: Vec<ArtboardOut>,
    problems: Vec<String>,
}

/// The board as the viewer draws it: every artboard placed, at its frame's
/// size, with its page's URL, and what's wrong with the canvas.
pub(super) fn board(dir: &Path) -> String {
    let board = match canvas::load(dir) {
        Ok(c) => lay_out(&c, dir),
        Err(why) => Board {
            name: "Canvas".into(),
            start: None,
            artboards: Vec::new(),
            problems: vec![why],
        },
    };
    serde_json::to_string(&board).unwrap_or_default()
}

/// A single native WebView constrained to one canvas or localhost dev server.
pub(super) struct PrototypeView {
    webview: Entity<WebView>,
    kind: PreviewKind,
    viewport: ViewportPreset,
    pin_mode: bool,
    shown: bool,
    fingerprint: Option<u64>,
}

impl PrototypeView {
    fn build(
        kind: PreviewKind,
        theme: String,
        pin_tx: Option<futures::channel::mpsc::UnboundedSender<PinMessage>>,
        window: &mut Window,
    ) -> anyhow::Result<(PreviewKind, wry::WebView)> {
        let mut builder = wry::WebViewBuilder::new()
            .with_incognito(true)
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_clipboard(false)
            .with_ipc_handler(move |request| {
                if let Some(pin) = parse_ipc_pin(request.body())
                    && let Some(tx) = &pin_tx
                {
                    let _ = tx.unbounded_send(pin);
                }
            });

        let resolved_kind = match kind {
            PreviewKind::Canvas { dir } => {
                let dir = dir.canonicalize()?;
                if !dir.join(canvas::MANIFEST).is_file() {
                    anyhow::bail!("{} is not a canvas", dir.display());
                }
                let served_dir = dir.clone();
                let served_theme = theme;
                builder = builder
                    .with_url(&canvas_url(""))
                    // Prototype links stay on this one local origin. Real sign-in is
                    // intentionally an OS-browser/dev-app concern, never this view.
                    .with_navigation_handler(|url| {
                        url.strip_prefix("chat-prototype://canvas/")
                            .is_some_and(|path| {
                                let path = path.split(['?', '#']).next().unwrap_or_default();
                                path.is_empty() || mime(Path::new(path)).starts_with("text/html")
                            })
                    })
                    .with_custom_protocol(SCHEME.into(), move |_, request| {
                        serve(&served_dir, &served_theme, request)
                    });
                PreviewKind::Canvas { dir }
            }
            PreviewKind::Localhost { url } => {
                if !is_allowed_localhost_url(&url) {
                    anyhow::bail!("disallowed dev preview url: {url}");
                }
                builder = builder
                    .with_url(&url)
                    .with_navigation_handler(|nav| is_allowed_localhost_url(&nav))
                    .with_initialization_script(LOCALHOST_PIN_SCRIPT);
                PreviewKind::Localhost { url }
            }
        };

        let raw = builder.build_as_child(window)?;
        Ok((resolved_kind, raw))
    }

    fn from_raw(
        kind: PreviewKind,
        raw: wry::WebView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let fingerprint = match &kind {
            PreviewKind::Canvas { dir } => canvas_fingerprint(dir),
            PreviewKind::Localhost { .. } => None,
        };
        let webview = cx.new(|cx| WebView::new(raw, window, cx));
        Self {
            webview,
            kind,
            viewport: ViewportPreset::Desktop,
            pin_mode: false,
            shown: true,
            fingerprint,
        }
    }

    fn reload(&self, cx: &App) {
        let _ = self.webview.read(cx).raw().reload();
    }

    fn set_viewport(&mut self, preset: ViewportPreset, cx: &mut Context<Self>) {
        if self.viewport != preset {
            self.viewport = preset;
            cx.notify();
        }
    }

    fn toggle_pin_mode(&mut self, cx: &mut Context<Self>) {
        self.pin_mode = !self.pin_mode;
        let _ = self
            .webview
            .read(cx)
            .raw()
            .evaluate_script(&format!("window.__chatSetPinMode?.({});", self.pin_mode));
        cx.notify();
    }

    pub(super) fn set_shown(&mut self, shown: bool, cx: &mut App) {
        if self.shown != shown {
            self.shown = shown;
            self.webview
                .update(cx, |view, _| if shown { view.show() } else { view.hide() });
        }
    }
}

impl Render for PrototypeView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let PreviewKind::Localhost { url } = &self.kind else {
            return div().size_full().child(self.webview.clone()).into_any_element();
        };

        let colors = palette(cx);
        let url_label = url.clone();
        let toolbar = div()
            .h(px(36.))
            .w_full()
            .px_3()
            .flex()
            .items_center()
            .justify_between()
            .gap_2()
            .bg(rgb(colors.chrome))
            .border_b_1()
            .border_color(rgb(colors.border))
            .child(
                div()
                    .text_size(px(crate::theme::scaled_ui(12.)))
                    .text_color(rgb(colors.muted))
                    .truncate()
                    .child(url_label),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_1()
                    .children(ViewportPreset::ALL.into_iter().map(|preset| {
                        let active = self.viewport == preset;
                        div()
                            .id(("dev-viewport", preset as usize))
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .bg(rgb(if active { colors.selected } else { colors.chrome }))
                            .text_color(rgb(if active { colors.text } else { colors.muted }))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .on_click(cx.listener(move |s, _, _, cx| s.set_viewport(preset, cx)))
                            .child(preset.label())
                    }))
                    .child(
                        div()
                            .id("dev-pin-toggle")
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .bg(rgb(if self.pin_mode {
                                colors.selected
                            } else {
                                colors.chrome
                            }))
                            .text_color(rgb(if self.pin_mode {
                                colors.blue
                            } else {
                                colors.muted
                            }))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .on_click(cx.listener(|s, _, _, cx| s.toggle_pin_mode(cx)))
                            .child("Pin"),
                    )
                    .child(
                        div()
                            .id("dev-reload")
                            .px_2()
                            .py_0p5()
                            .rounded(px(6.))
                            .cursor_pointer()
                            .text_size(px(crate::theme::scaled_ui(11.)))
                            .text_color(rgb(colors.muted))
                            .hover(|s| s.bg(rgb(colors.hover)).text_color(rgb(colors.text)))
                            .on_click(cx.listener(|s, _, _, cx| s.reload(cx)))
                            .child("Reload"),
                    ),
            );

        let body = if let Some(width) = self.viewport.width() {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .flex()
                .justify_center()
                .bg(rgb(colors.chrome))
                .child(
                    div()
                        .w(px(width))
                        .h_full()
                        .border_x_1()
                        .border_color(rgb(colors.border))
                        .child(self.webview.clone()),
                )
                .into_any_element()
        } else {
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .child(self.webview.clone())
                .into_any_element()
        };

        div()
            .size_full()
            .flex()
            .flex_col()
            .child(toolbar)
            .child(body)
            .into_any_element()
    }
}

impl super::Workspace {
    /// The native content for a prototype tab. It is created only when the tab
    /// becomes visible, and a failed canvas stays a harmless local error view.
    pub(super) fn prototype_view(
        &mut self,
        tab_id: usize,
        dir: &Path,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // GPUI's headless test window has no native child handle. Production
        // always builds the real WebView; tests still exercise tab routing.
        if cfg!(test) {
            return div()
                .size_full()
                .p_4()
                .child("Prototype preview is unavailable in the headless test window.")
                .into_any_element();
        }
        if !self.prototypes.views.contains_key(&tab_id) {
            let theme = theme_css(&palette(cx), &ui_font(), &mono(), ui_size());
            let kind = match dir.to_str() {
                Some(url) if is_allowed_localhost_url(url) => PreviewKind::Localhost {
                    url: url.to_string(),
                },
                _ => PreviewKind::Canvas {
                    dir: dir.to_path_buf(),
                },
            };
            let built = PrototypeView::build(kind, theme, self.prototypes.pin_tx.clone(), window);
            let Ok((kind, raw)) = built else {
                return div()
                    .size_full()
                    .p_4()
                    .child("This local prototype could not be opened.")
                    .into_any_element();
            };
            let view = cx.new(|cx| PrototypeView::from_raw(kind, raw, window, cx));
            self.prototypes.views.insert(tab_id, view);
        }
        self.prototypes.views[&tab_id].clone().into_any_element()
    }

    /// Open a localhost dev server preview tab when `url` is a local loopback origin.
    pub(super) fn open_dev_preview(&mut self, url: String, cx: &mut Context<Self>) {
        if !is_allowed_localhost_url(&url) {
            return;
        }
        self.open(super::TabKind::Prototype(PathBuf::from(url)), cx);
        if let Some(tab) = self.tabs.get(self.active)
            && let Some(view) = self.prototypes.views.get(&tab.id)
        {
            view.read(cx).reload(cx);
        }
    }

    /// Reload any open canvas prototype views whose `.chat/canvases/<name>/` files changed.
    pub(super) fn reload_changed_canvases(&mut self, cx: &mut Context<Self>) {
        let views: Vec<Entity<PrototypeView>> = self.prototypes.views.values().cloned().collect();
        for view in views {
            view.update(cx, |v, cx| {
                let PreviewKind::Canvas { dir } = &v.kind else {
                    return;
                };
                let next = canvas_fingerprint(dir);
                if next.is_some() && next != v.fingerprint {
                    v.fingerprint = next;
                    v.reload(cx);
                }
            });
        }
    }

    /// Native child webviews are not part of GPUI's tab stack, so hide each
    /// one explicitly as tab selection or an overlay changes.
    pub(super) fn observe_prototype_visibility(&mut self, cx: &mut Context<Self>) {
        let active = self.tabs.get(self.active).map(|tab| tab.id);
        self.prototypes
            .views
            .retain(|id, _| self.tabs.iter().any(|tab| tab.id == *id));
        for (id, view) in &self.prototypes.views {
            let covered = self.prefs_open
                || self.prefs_exiting
                || self.popup.is_some()
                || self.launcher.open
                || self.renaming.is_some()
                || self.dashboard.is_some()
                || self.remote.open
                || self.usage_open();
            view.update(cx, |view, cx| {
                view.set_shown(Some(*id) == active && !covered, cx)
            });
        }
    }

    /// Canvas roots available to the current project picker. Chats have a
    /// private scratch root; named projects keep each folder/worktree local.
    pub(super) fn prototype_roots(&self) -> Vec<PathBuf> {
        let project = self.current_project();
        let Some(thread) = self.current_thread() else {
            return project.path.as_ref().map_or_else(
                || vec![crate::settings::Settings::scratch()],
                |root| vec![root.clone()],
            );
        };
        let roots = project.roots();
        if roots.is_empty() {
            vec![crate::settings::Settings::scratch()]
        } else {
            roots
                .into_iter()
                .map(|root| thread.worktrees.get(&root).cloned().unwrap_or(root))
                .collect()
        }
    }

    /// Open a picker-selected canvas only when it remains beneath a current
    /// project canvas root. This prevents a stale menu item becoming a file
    /// escape after folders are moved or replaced with symlinks.
    pub(super) fn open_prototype(&mut self, dir: PathBuf, cx: &mut Context<Self>) {
        let Ok(dir) = dir.canonicalize() else { return };
        let valid = self
            .prototype_roots()
            .into_iter()
            .filter_map(|root| root.canonicalize().ok())
            .any(|root| {
                let canvases = root.join(canvas::DIR);
                dir.starts_with(&canvases)
                    && dir.parent() == Some(canvases.as_path())
                    && dir.join(canvas::MANIFEST).is_file()
            });
        if valid {
            self.open(super::TabKind::Prototype(dir), cx);
            if let Some(tab) = self.tabs.get(self.active)
                && let Some(view) = self.prototypes.views.get(&tab.id)
            {
                view.read(cx).reload(cx);
            }
        }
    }

    /// Apply a scoped MCP request to the thread's active worktree. Scratch
    /// chats use their private scratch root, without making it a Git project.
    pub(super) fn on_prototype_call(
        &mut self,
        thread: usize,
        call: crate::worktree_tool::PrototypeCall,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Result<String, String> {
        if self.current_thread().map(|current| current.id) != Some(thread) {
            return Err(
                "This prototype request belongs to a thread that is not currently open.".into(),
            );
        }
        let root = self.prototype_root_for(Some(thread));
        let dir = match call {
            crate::worktree_tool::PrototypeCall::Create { name, platform } => {
                let platform = match platform.as_str() {
                    "mobile" => Platform::Mobile,
                    "web" => Platform::Web,
                    _ => return Err("The prototype platform must be mobile or web.".into()),
                };
                canvas::create(&root, &name, platform).map_err(|error| {
                    format!(
                        "Could not create a prototype in {}: {error}",
                        root.display()
                    )
                })?
            }
            crate::worktree_tool::PrototypeCall::Open { canvas: name } => {
                canvas::find(&root, &name).ok_or_else(|| {
                    format!(
                        "There is no canvas named {name:?} in {}.",
                        canvas::canvases_dir(&root).display()
                    )
                })?
            }
        };
        let shown_as = dir
            .canonicalize()
            .unwrap_or(dir.clone())
            .display()
            .to_string();
        let report = canvas::describe(&dir, &shown_as);
        self.open_prototype(dir.clone(), cx);
        if !self
            .tabs
            .iter()
            .any(|tab| tab.kind == super::TabKind::Prototype(dir.clone()))
        {
            return Err("The canvas is no longer inside this thread's prototype root.".into());
        }
        Ok(report)
    }

    fn prototype_root_for(&self, thread_id: Option<usize>) -> PathBuf {
        let project = self
            .projects
            .iter()
            .find(|project| {
                thread_id.is_some_and(|id| project.threads.iter().any(|thread| thread.id == id))
            })
            .unwrap_or_else(|| self.current_project());
        let Some(root) = project.path.as_ref() else {
            return crate::settings::Settings::scratch();
        };
        project
            .threads
            .iter()
            .find(|thread| Some(thread.id) == thread_id)
            .and_then(|thread| thread.worktrees.get(root))
            .cloned()
            .unwrap_or_else(|| root.clone())
    }
}

fn canvas_url(relative: &str) -> String {
    let mut url = format!("{SCHEME}://canvas/");
    for byte in relative.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                url.push(byte as char)
            }
            _ => url.push_str(&format!("%{byte:02X}")),
        }
    }
    url
}

fn unescape(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let source = text.as_bytes();
    let mut at = 0;
    while at < source.len() {
        if source[at] == b'%' {
            let hex = std::str::from_utf8(source.get(at + 1..at + 3)?).ok()?;
            bytes.push(u8::from_str_radix(hex, 16).ok()?);
            at += 3;
        } else {
            bytes.push(source[at]);
            at += 1;
        }
    }
    String::from_utf8(bytes).ok()
}

fn response(
    status: StatusCode,
    kind: &str,
    body: impl Into<Vec<u8>>,
) -> Response<Cow<'static, [u8]>> {
    Response::builder()
        .status(status)
        .header(CONTENT_TYPE, kind)
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", "default-src 'none'; sandbox")
        .body(Cow::Owned(body.into()))
        .unwrap()
}

fn html_response(body: impl Into<Vec<u8>>, shell: bool) -> Response<Cow<'static, [u8]>> {
    // Screens are a local, sandboxed design surface: inline CSS/JS makes the
    // prototype practical, while network, forms, frames and plugins stay off.
    let policy = if shell {
        // The board fetches its own manifest and frames only same-origin
        // artboards. It never connects beyond this custom canvas origin.
        "default-src 'self' data:; connect-src 'self'; form-action 'none'; frame-src 'self'; object-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'"
    } else {
        "default-src 'self' data:; connect-src 'none'; form-action 'none'; frame-src 'none'; object-src 'none'; img-src 'self' data:; style-src 'self' 'unsafe-inline'; script-src 'self' 'unsafe-inline'"
    };
    Response::builder()
        .status(StatusCode::OK)
        .header(CONTENT_TYPE, "text/html; charset=utf-8")
        .header("Cache-Control", "no-store")
        .header("X-Content-Type-Options", "nosniff")
        .header("Content-Security-Policy", policy)
        .body(Cow::Owned(body.into()))
        .unwrap()
}

fn regular_file(dir: &Path, relative: &str) -> Option<PathBuf> {
    let relative = unescape(relative)?;
    let path = Path::new(&relative);
    if relative.is_empty()
        || path
            .components()
            .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return None;
    }
    let file = canvas::inside(dir, &relative)?;
    let file = file.canonicalize().ok()?;
    (file.starts_with(dir) && std::fs::metadata(&file).ok()?.is_file()).then_some(file)
}

fn mime(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("json") => "application/json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("webp") => "image/webp",
        _ => "application/octet-stream",
    }
}

fn serve(dir: &Path, theme: &str, request: Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let path = request.uri().path().trim_start_matches('/');
    if path.is_empty() {
        return if request.uri().query() == Some("board") {
            response(StatusCode::OK, "application/json", board(dir))
        } else {
            html_response(page(dir, theme), true)
        };
    }
    let Some(file) = regular_file(dir, path) else {
        return response(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            "Not found",
        );
    };
    match std::fs::read(&file) {
        Ok(bytes) if mime(&file).starts_with("text/html") => html_response(bytes, false),
        Ok(bytes) => response(StatusCode::OK, mime(&file), bytes),
        Err(_) => response(
            StatusCode::NOT_FOUND,
            "text/plain; charset=utf-8",
            "Not found",
        ),
    }
}

fn lay_out(c: &Canvas, dir: &Path) -> Board {
    let artboards = c
        .placed()
        .into_iter()
        .map(|p| {
            let path = canvas::inside(dir, &p.artboard.file);
            ArtboardOut {
                id: p.artboard.id.clone(),
                name: p.artboard.name.clone(),
                file: p.artboard.file.clone(),
                url: path
                    .as_deref()
                    .and_then(|path| path.strip_prefix(dir).ok())
                    .map(|path| canvas_url(&path.to_string_lossy()))
                    .unwrap_or_default(),
                exists: path.is_some_and(|p| p.is_file()),
                frame: FrameOut {
                    width: p.frame.width,
                    height: p.frame.height,
                },
                x: p.x,
                y: p.y,
            }
        })
        .collect();
    Board {
        name: c.name.clone(),
        start: c.start.clone(),
        artboards,
        problems: c.problems(dir),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::canvas::Artboard;

    #[test]
    fn lays_out_the_board() {
        let root = std::env::temp_dir().join(format!("chat-canvas-view-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let dir = canvas::create(&root, "Recipe <app>", Platform::Mobile).unwrap();
        std::fs::write(dir.join("screens/home.html"), "<p>home</p>").unwrap();
        let mut c = canvas::load(&dir).unwrap();
        c.artboards = vec![
            Artboard {
                id: "home".into(),
                name: "Home".into(),
                file: "screens/home.html".into(),
                frame: None,
                x: None,
                y: None,
                place: Default::default(),
            },
            Artboard {
                id: "recipe".into(),
                name: "Recipe".into(),
                file: "screens/recipe.html".into(),
                frame: Some("iphone-se".into()),
                x: None,
                y: None,
                place: Default::default(),
            },
        ];
        c.start = Some("home".into());
        canvas::save(&dir, &c).unwrap();

        let board: serde_json::Value = serde_json::from_str(&board(&dir)).unwrap();
        assert_eq!(board["name"], "Recipe <app>");
        assert_eq!(board["start"], "home");
        assert_eq!(board["artboards"][0]["exists"], true);
        assert_eq!(
            board["artboards"][0]["url"],
            canvas_url("screens/home.html")
        );
        assert_eq!(board["artboards"][1]["exists"], false);
        assert_eq!(board["artboards"][0]["frame"]["width"], 393.);
        assert_eq!(board["artboards"][1]["frame"]["width"], 375.);
        assert_eq!(board["artboards"][1]["x"], 393. + 120.);
        assert_eq!(board["problems"].as_array().unwrap().len(), 1, "{board}");

        let page = page(&dir, ":root{}");
        assert!(page.contains("<title>Recipe &lt;app&gt;</title>"));
        assert!(page.contains("Refresh canvas") && !page.contains("{{"));
        // A canvas that can't be read still gets a board, saying why.
        std::fs::write(dir.join("canvas.json"), "{").unwrap();
        let broken: serde_json::Value = serde_json::from_str(&super::board(&dir)).unwrap();
        assert!(
            broken["problems"][0]
                .as_str()
                .unwrap()
                .contains("isn't a canvas")
        );
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn localhost_url_validation() {
        assert!(is_allowed_localhost_url("http://127.0.0.1:3000"));
        assert!(is_allowed_localhost_url("http://127.0.0.1:5173/dashboard?tab=1"));
        assert!(is_allowed_localhost_url("http://localhost:8080/"));
        assert!(is_allowed_localhost_url("http://localhost"));
        assert!(is_allowed_localhost_url("http://127.0.0.1/app"));

        assert!(!is_allowed_localhost_url("http://localhost.evil.com:3000"));
        assert!(!is_allowed_localhost_url("http://127.0.0.1.evil.com"));
        assert!(!is_allowed_localhost_url("http://127.0.0.1:abc"));
        assert!(!is_allowed_localhost_url("https://example.com"));
        assert!(!is_allowed_localhost_url("file:///etc/passwd"));
        assert!(!is_allowed_localhost_url("chat-prototype://canvas/"));
    }

    #[test]
    fn ipc_pin_parsing_and_formatting() {
        let raw = r#"{"type":"pin","selector":"button.primary","tag":"button","text":"  Save\n  Changes  ","rect":{"x":12,"y":24,"w":120.4,"h":36.2}}"#;
        let pin = parse_ipc_pin(raw).expect("valid pin message");
        assert_eq!(
            pin.format_chip(),
            "[Visual Pin · button button.primary (120×36) \"Save Changes\"]"
        );

        let empty_text = r#"{"type":"pin","selector":"div#hero","tag":"div","text":"","rect":{"x":0,"y":0,"w":800,"h":400}}"#;
        let pin2 = parse_ipc_pin(empty_text).expect("valid pin without text");
        assert_eq!(pin2.format_chip(), "[Visual Pin · div div#hero (800×400)]");

        assert!(parse_ipc_pin(r#"{"type":"other"}"#).is_none());
        assert!(parse_ipc_pin("not json").is_none());
    }

    #[test]
    fn viewport_presets_and_fingerprint() {
        assert_eq!(ViewportPreset::Desktop.width(), None);
        assert_eq!(ViewportPreset::Tablet.width(), Some(768.0));
        assert_eq!(ViewportPreset::Mobile.width(), Some(390.0));

        let root = std::env::temp_dir().join(format!("chat-canvas-fp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("screens")).unwrap();
        std::fs::write(root.join("canvas.json"), "{}").unwrap();
        let fp1 = canvas_fingerprint(&root).unwrap();
        std::fs::write(root.join("screens/home.html"), "<p>hi</p>").unwrap();
        let fp2 = canvas_fingerprint(&root).unwrap();
        assert_ne!(fp1, fp2);
        let _ = std::fs::remove_dir_all(&root);
    }
}
