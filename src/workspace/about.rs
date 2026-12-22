//! Native About panel showing the app version and build commit.

/// Returns `(version, short_commit)` for display in the About panel.
pub fn version_info() -> (&'static str, String) {
    let version = env!("CARGO_PKG_VERSION");
    let commit = option_env!("CHAT_BUILD_COMMIT")
        .filter(|s| !s.is_empty())
        .unwrap_or("dev")
        .chars()
        .take(7)
        .collect();
    (version, commit)
}

/// Shows macOS's standard About panel with the app icon, name, version, and
/// build commit (for example `Version 0.1.0 (abc1234)`).
#[cfg(target_os = "macos")]
#[allow(unexpected_cfgs)] // objc's macros test cfgs of their own.
pub fn show_about() {
    use cocoa::base::{id, nil};
    use cocoa::foundation::NSAutoreleasePool;
    use objc::{class, msg_send, sel, sel_impl};

    let (version, commit) = version_info();
    // SAFETY: AppKit objects are accessed on the main thread, where actions run.
    // The autorelease pool is drained after the panel call finishes synchronously.
    unsafe {
        let pool = NSAutoreleasePool::new(nil);
        let string = |s: &str| -> id {
            let s = std::ffi::CString::new(s).unwrap_or_default();
            msg_send![class!(NSString), stringWithUTF8String: s.as_ptr()]
        };
        let options: id = msg_send![class!(NSMutableDictionary), dictionary];
        let put = |key: &str, value: &str| {
            let _: () = msg_send![options, setObject: string(value) forKey: string(key)];
        };
        put("ApplicationName", "Chat");
        put("ApplicationVersion", version);
        // AppKit shows the bundle's build number in parentheses unless this
        // replaces it; an empty value leaves just the version.
        put("Version", &commit);
        put("Copyright", "A native GPUI agent IDE\n© 2026 De-Great Yartey");
        let app: id = msg_send![class!(NSApplication), sharedApplication];
        let _: () = msg_send![app, activateIgnoringOtherApps: true];
        let _: () = msg_send![app, orderFrontStandardAboutPanelWithOptions: options];
        let _: () = msg_send![pool, drain];
    }
}

#[cfg(not(target_os = "macos"))]
pub fn show_about() {}

#[cfg(test)]
mod tests {
    use super::version_info;

    #[test]
    fn version_info_exposes_version_and_short_commit() {
        let (version, commit) = version_info();
        assert_eq!(version, env!("CARGO_PKG_VERSION"));
        assert!(!commit.is_empty());
        assert!(commit.len() <= 7);
    }
}
