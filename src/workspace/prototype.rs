//! The canvas viewer as the browser tab shows it: a page the app makes for a
//! canvas folder, in Chat's own colours and fonts, and the board it lays out
//! from `canvas.json` (served at `?board`).
use crate::canvas::{self, Canvas, Platform};
use crate::theme::{Palette, mono, palette, ui_font, ui_size};
use gpui::{
    AnyElement, App, AppContext, Context, Entity, IntoElement, ParentElement, Render, Styled,
    Window, div,
};
use gpui_component::webview::WebView;
use std::{
    borrow::Cow,
    collections::HashMap,
    path::{Component, Path, PathBuf},
};
use wry::http::{Request, Response, StatusCode, header::CONTENT_TYPE};

const SCHEME: &str = "chat-prototype";

#[derive(Default)]
pub(super) struct PrototypeState {
    views: HashMap<usize, Entity<PrototypeView>>,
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

/// A single native WebView constrained to one canvas. It has no address bar,
/// arbitrary navigation, JavaScript bridge, or access to project files.
pub(super) struct PrototypeView {
    webview: Entity<WebView>,
    shown: bool,
}

impl PrototypeView {
    fn build(
        dir: PathBuf,
        theme: String,
        window: &mut Window,
    ) -> anyhow::Result<(PathBuf, wry::WebView)> {
        let dir = dir.canonicalize()?;
        if !dir.join(canvas::MANIFEST).is_file() {
            anyhow::bail!("{} is not a canvas", dir.display());
        }
        let served_dir = dir.clone();
        let served_theme = theme.clone();
        let raw = wry::WebViewBuilder::new()
            .with_incognito(true)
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
            .with_new_window_req_handler(|_, _| wry::NewWindowResponse::Deny)
            .with_clipboard(false)
            .with_custom_protocol(SCHEME.into(), move |_, request| {
                serve(&served_dir, &served_theme, request)
            })
            .build_as_child(window)?;
        Ok((dir, raw))
    }

    fn from_raw(
        _dir: PathBuf,
        raw: wry::WebView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let webview = cx.new(|cx| WebView::new(raw, window, cx));
        Self {
            webview,
            shown: true,
        }
    }

    fn reload(&self, cx: &App) {
        let _ = self.webview.read(cx).raw().reload();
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
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.webview.clone())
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
            let built = PrototypeView::build(dir.to_path_buf(), theme, window);
            let Ok((dir, raw)) = built else {
                return div()
                    .size_full()
                    .p_4()
                    .child("This local prototype could not be opened.")
                    .into_any_element();
            };
            let view = cx.new(|cx| PrototypeView::from_raw(dir, raw, window, cx));
            self.prototypes.views.insert(tab_id, view);
        }
        self.prototypes.views[&tab_id].clone().into_any_element()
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
}
