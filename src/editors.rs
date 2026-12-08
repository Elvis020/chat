//! Other apps a file can be opened in: the code editors installed on this Mac,
//! each with its icon, found once at startup.
use std::path::{Path, PathBuf};
use std::process::Command;

/// An installed editor.
#[derive(Clone, Debug)]
pub struct Editor {
    pub name: String,
    /// The `.app` bundle.
    pub app: PathBuf,
    /// The app's icon as a PNG, cached; `None` when it couldn't be read.
    pub icon: Option<PathBuf>,
    /// Whether it opens a folder as a project, not just files.
    pub folders: bool,
}

/// Editors looked for, by bundle name, in the order they're listed. The bool
/// says whether each opens folders.
const KNOWN: &[(&str, bool)] = &[
    ("Zed", true),
    ("Zed Preview", true),
    ("Visual Studio Code", true),
    ("Visual Studio Code - Insiders", true),
    ("Cursor", true),
    ("Windsurf", true),
    ("Kiro", true),
    ("Antigravity", true),
    ("VSCodium", true),
    ("Sublime Text", true),
    ("Nova", true),
    ("BBEdit", true),
    ("CotEditor", false),
    ("Fleet", true),
    ("IntelliJ IDEA", true),
    ("IntelliJ IDEA CE", true),
    ("IntelliJ IDEA Ultimate", true),
    ("WebStorm", true),
    ("RustRover", true),
    ("PyCharm", true),
    ("PyCharm CE", true),
    ("PyCharm Community Edition", true),
    ("GoLand", true),
    ("CLion", true),
    ("PhpStorm", true),
    ("Android Studio", true),
    ("MacVim", true),
    ("Neovide", true),
    ("Xcode", true),
    ("TextEdit", false),
];

/// Web browsers looked for on macOS, offered alongside editors for HTML files.
const KNOWN_BROWSERS: &[&str] = &[
    "Safari",
    "Safari Technology Preview",
    "Google Chrome",
    "Google Chrome Canary",
    "Arc",
    "Dia",
    "Helium",
    "Zen",
    "Zen Browser",
    "Brave Browser",
    "Firefox",
    "Firefox Developer Edition",
    "Firefox Nightly",
    "Microsoft Edge",
    "Orion",
    "Vivaldi",
    "Opera",
    "DuckDuckGo",
    "Chromium",
    "Tor Browser",
];

/// Whether `path` is an HTML document that should offer web browser options.
pub fn is_html(path: &Path) -> bool {
    path.extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            ext.eq_ignore_ascii_case("html")
                || ext.eq_ignore_ascii_case("htm")
                || ext.eq_ignore_ascii_case("xhtml")
        })
}

/// Finder, for revealing a file rather than opening it.
pub const FINDER: &str = "/System/Library/CoreServices/Finder.app";

fn search_dirs() -> Vec<PathBuf> {
    let mut dirs = vec![PathBuf::from("/Applications")];
    if let Some(home) = std::env::var_os("HOME") {
        dirs.push(PathBuf::from(home).join("Applications"));
    }
    dirs.push("/System/Applications".into());
    dirs
}

/// The editors installed, with their icons. Slow-ish (it reads bundles and may
/// convert icons), so call it off the main thread.
pub fn installed() -> Vec<Editor> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    installed_in(&search_dirs(), icon)
}

/// The web browsers installed, led by the user's macOS default browser when
/// resolved, each with its cached icon. Call off the main thread.
pub fn installed_browsers() -> Vec<Editor> {
    if !cfg!(target_os = "macos") {
        return Vec::new();
    }
    browsers_in(&search_dirs(), default_browser_app(), icon)
}

fn browsers_in(
    dirs: &[PathBuf],
    default_app: Option<PathBuf>,
    resolve_icon: impl Fn(&Path) -> Option<PathBuf>,
) -> Vec<Editor> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    if let Some(app) = default_app.filter(|p| p.is_dir())
        && let Some(name) = app.file_stem().map(|s| s.to_string_lossy().into_owned())
        && !name.is_empty()
    {
        seen.insert(name.clone());
        out.push(Editor {
            name,
            icon: resolve_icon(&app),
            app,
            folders: false,
        });
    }
    for &name in KNOWN_BROWSERS {
        if seen.contains(name) {
            continue;
        }
        let Some(app) = dirs
            .iter()
            .map(|d| d.join(format!("{name}.app")))
            .find(|p| p.is_dir())
        else {
            continue;
        };
        seen.insert(name.to_string());
        out.push(Editor {
            name: name.to_string(),
            icon: resolve_icon(&app),
            app,
            folders: false,
        });
    }
    out
}

#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)]
fn default_browser_app() -> Option<PathBuf> {
    use cocoa::base::{id, nil};
    use cocoa::foundation::{NSAutoreleasePool, NSString};
    use objc::{class, msg_send, sel, sel_impl};

    // SAFETY: queries public `NSWorkspace` for the application registered to
    // open `https` URLs; strings are copied before draining the pool.
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        let probe = NSString::alloc(nil).init_str("https://example.com").autorelease();
        let url: id = msg_send![class!(NSURL), URLWithString: probe];
        let found = if url != nil {
            let ws: id = msg_send![class!(NSWorkspace), sharedWorkspace];
            let app_url: id = if ws != nil {
                msg_send![ws, URLForApplicationToOpenURL: url]
            } else {
                nil
            };
            if app_url != nil {
                let path: id = msg_send![app_url, path];
                if path != nil {
                    let utf8 = path.UTF8String();
                    (!utf8.is_null()).then(|| {
                        PathBuf::from(std::ffi::CStr::from_ptr(utf8).to_string_lossy().into_owned())
                    })
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        pool.drain();
        found.filter(|p| p.is_dir())
    }
}

#[cfg(not(target_os = "macos"))]
fn default_browser_app() -> Option<PathBuf> {
    None
}

fn installed_in(dirs: &[PathBuf], resolve_icon: impl Fn(&Path) -> Option<PathBuf>) -> Vec<Editor> {
    KNOWN
        .iter()
        .filter_map(|&(name, folders)| {
            let app = dirs.iter().map(|d| d.join(format!("{name}.app"))).find(|p| p.is_dir())?;
            Some(Editor { name: name.to_string(), icon: resolve_icon(&app), app, folders })
        })
        .collect()
}

fn plist_string(plist: &Path, key: &str) -> Option<String> {
    let raw = Command::new("plutil").args(["-extract", key, "raw"]).arg(plist).output().ok()?;
    if !raw.status.success() {
        return None;
    }
    let value = String::from_utf8_lossy(&raw.stdout).trim().to_string();
    (!value.is_empty()).then_some(value)
}

fn icon_icns_path(app: &Path) -> Option<PathBuf> {
    let plist = app.join("Contents/Info.plist");
    let file = plist_string(&plist, "CFBundleIconFile")
        .or_else(|| plist_string(&plist, "CFBundleIconName"))?;
    let filename = if file.ends_with(".icns") { file } else { format!("{file}.icns") };
    Some(app.join("Contents/Resources").join(filename))
}

/// An app's icon as a PNG, converted from its `.icns` into the cache once.
pub fn icon(app: &Path) -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let cache = PathBuf::from(home).join("Library/Caches/Chat/app-icons");
    let name = app.file_stem()?.to_string_lossy().into_owned();
    let out = cache.join(format!("{name}.png"));
    let icns = icon_icns_path(app)?;
    let modified = |p: &Path| std::fs::metadata(p).and_then(|m| m.modified()).ok();
    // Fresh as long as the app hasn't been updated since.
    if out.is_file() && modified(&out) >= modified(&icns) {
        return Some(out);
    }
    std::fs::create_dir_all(&cache).ok()?;
    let ok = Command::new("sips")
        .args(["-s", "format", "png", "-Z", "64"])
        .arg(&icns)
        .arg("--out")
        .arg(&out)
        .output()
        .is_ok_and(|o| o.status.success());
    (ok && out.is_file()).then_some(out)
}

/// What the Open with menus offer: the editors, installed browsers (for HTML
/// files), and Finder's icon for Reveal.
#[derive(Default)]
pub struct Editors {
    pub list: Vec<Editor>,
    pub browsers: Vec<Editor>,
    pub finder: Option<PathBuf>,
}

/// Look everything up; call it off the main thread.
pub fn load() -> Editors {
    Editors {
        list: installed(),
        browsers: installed_browsers(),
        finder: icon(Path::new(FINDER)),
    }
}

/// Open `path` in the app at `app`, waiting on `open` off the caller's thread.
pub fn open(app: &Path, path: &Path) {
    let (app, path) = (app.to_path_buf(), path.to_path_buf());
    std::thread::spawn(move || {
        if let Err(e) = Command::new("open").arg("-a").arg(&app).arg(&path).status() {
            eprintln!("couldn't open {} in {}: {e}", path.display(), app.display());
        }
    });
}

/// Open `path` with the system's default application (fallback when no specific
/// browser bundle was discovered).
pub fn open_default(path: &Path) {
    let path = path.to_path_buf();
    std::thread::spawn(move || {
        if let Err(e) = Command::new("open").arg(&path).status() {
            eprintln!("couldn't open {}: {e}", path.display());
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "chat-editors-{label}-{}-{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write_plist(app: &Path, entries: &[(&str, &str)]) {
        let contents = app.join("Contents");
        std::fs::create_dir_all(&contents).unwrap();
        let mut xml = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
             <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
             <plist version=\"1.0\">\n<dict>\n",
        );
        for (k, v) in entries {
            xml.push_str(&format!("  <key>{k}</key>\n  <string>{v}</string>\n"));
        }
        xml.push_str("</dict>\n</plist>\n");
        std::fs::write(contents.join("Info.plist"), xml).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn icon_path_uses_cf_bundle_icon_file_and_normalizes_extension() {
        let tmp = TempDir::new("icon-file");

        let without_ext = tmp.path().join("WithoutExt.app");
        write_plist(&without_ext, &[("CFBundleIconFile", "Code"), ("CFBundleIconName", "FallbackIcon")]);
        assert_eq!(icon_icns_path(&without_ext), Some(without_ext.join("Contents/Resources/Code.icns")));

        let with_ext = tmp.path().join("WithExt.app");
        write_plist(&with_ext, &[("CFBundleIconFile", "icon.icns")]);
        assert_eq!(icon_icns_path(&with_ext), Some(with_ext.join("Contents/Resources/icon.icns")));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn icon_path_falls_back_to_cf_bundle_icon_name() {
        let tmp = TempDir::new("icon-fallback");

        let missing_file_key = tmp.path().join("MissingKey.app");
        write_plist(&missing_file_key, &[("CFBundleIconName", "AppIcon")]);
        assert_eq!(
            icon_icns_path(&missing_file_key),
            Some(missing_file_key.join("Contents/Resources/AppIcon.icns"))
        );

        let empty_file_key = tmp.path().join("EmptyKey.app");
        write_plist(&empty_file_key, &[("CFBundleIconFile", ""), ("CFBundleIconName", "AppIcon")]);
        assert_eq!(
            icon_icns_path(&empty_file_key),
            Some(empty_file_key.join("Contents/Resources/AppIcon.icns"))
        );

        let whitespace_file_key = tmp.path().join("WhitespaceKey.app");
        write_plist(&whitespace_file_key, &[("CFBundleIconFile", "   "), ("CFBundleIconName", "AppIcon.icns")]);
        assert_eq!(
            icon_icns_path(&whitespace_file_key),
            Some(whitespace_file_key.join("Contents/Resources/AppIcon.icns"))
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn icon_path_returns_none_when_keys_or_plist_missing() {
        let tmp = TempDir::new("icon-missing");

        let no_keys = tmp.path().join("NoKeys.app");
        write_plist(&no_keys, &[("CFBundleName", "NoKeys")]);
        assert_eq!(icon_icns_path(&no_keys), None);

        let empty_both = tmp.path().join("EmptyBoth.app");
        write_plist(&empty_both, &[("CFBundleIconFile", ""), ("CFBundleIconName", "  ")]);
        assert_eq!(icon_icns_path(&empty_both), None);

        let no_plist = tmp.path().join("NoPlist.app");
        std::fs::create_dir_all(&no_plist).unwrap();
        assert_eq!(icon_icns_path(&no_plist), None);
    }

    #[test]
    fn installed_in_filters_orders_and_deduplicates_editors() {
        let primary = TempDir::new("apps-primary");
        let secondary = TempDir::new("apps-secondary");

        // Known editors spread across dirs out of KNOWN order.
        std::fs::create_dir(primary.path().join("TextEdit.app")).unwrap();
        std::fs::create_dir(primary.path().join("Antigravity.app")).unwrap();
        std::fs::create_dir(secondary.path().join("Zed.app")).unwrap();
        // Duplicate in secondary should be shadowed by primary.
        std::fs::create_dir(secondary.path().join("Antigravity.app")).unwrap();
        // Unknown bundle should be ignored.
        std::fs::create_dir(primary.path().join("NotAKnownEditor.app")).unwrap();
        // Regular file with a known .app name should be ignored.
        std::fs::write(primary.path().join("Cursor.app"), "not a bundle dir").unwrap();

        let dirs = vec![primary.path().to_path_buf(), secondary.path().to_path_buf()];
        let editors = installed_in(&dirs, |app| Some(app.join("fake-icon.png")));

        let summary: Vec<(&str, &Path, bool, Option<PathBuf>)> = editors
            .iter()
            .map(|e| (e.name.as_str(), e.app.as_path(), e.folders, e.icon.clone()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "Zed",
                    secondary.path().join("Zed.app").as_path(),
                    true,
                    Some(secondary.path().join("Zed.app/fake-icon.png")),
                ),
                (
                    "Antigravity",
                    primary.path().join("Antigravity.app").as_path(),
                    true,
                    Some(primary.path().join("Antigravity.app/fake-icon.png")),
                ),
                (
                    "TextEdit",
                    primary.path().join("TextEdit.app").as_path(),
                    false,
                    Some(primary.path().join("TextEdit.app/fake-icon.png")),
                ),
            ]
        );
    }

    #[test]
    fn browsers_in_leads_with_default_browser_and_deduplicates_known_browsers() {
        let primary = TempDir::new("browsers-primary");
        let custom_dir = TempDir::new("browsers-custom");

        std::fs::create_dir(primary.path().join("Safari.app")).unwrap();
        std::fs::create_dir(primary.path().join("Arc.app")).unwrap();
        std::fs::create_dir(primary.path().join("Google Chrome.app")).unwrap();
        let custom_default = custom_dir.path().join("Ladybird.app");
        std::fs::create_dir(&custom_default).unwrap();

        let dirs = vec![primary.path().to_path_buf()];
        // 1. Known default browser (`Arc`) moves to the front without duplicating later.
        let with_arc_default = browsers_in(
            &dirs,
            Some(primary.path().join("Arc.app")),
            |app| Some(app.join("icon.png")),
        );
        let names: Vec<&str> = with_arc_default.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, vec!["Arc", "Safari", "Google Chrome"]);

        // 2. Unlisted custom default browser (`Ladybird`) also leads the list.
        let with_custom_default =
            browsers_in(&dirs, Some(custom_default), |app| Some(app.join("icon.png")));
        let custom_names: Vec<&str> = with_custom_default.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(
            custom_names,
            vec!["Ladybird", "Safari", "Google Chrome", "Arc"]
        );
    }

    #[test]
    fn detects_html_extensions_case_insensitively() {
        assert!(is_html(Path::new("index.html")));
        assert!(is_html(Path::new("/tmp/PREVIEW.HTML")));
        assert!(is_html(Path::new("page.htm")));
        assert!(is_html(Path::new("doc.xhtml")));
        assert!(!is_html(Path::new("src/main.rs")));
        assert!(!is_html(Path::new("html")));
    }
}
