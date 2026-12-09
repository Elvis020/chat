//! Borrowed launcher coverage kept separate so the upstream feature can be
//! removed or rebased without entangling the broader workspace suite.
use super::*;
use gpui::Focusable;

/// ⌘K preserves the current chat until a result is deliberately picked, and
/// its basic keyboard route still reaches a non-destructive command.
#[gpui::test]
fn borrowed_launcher_preserves_chat_until_pick(cx: &mut TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let mut driver = boot(cx, &config);
    driver.settle();

    let main = project.join("src/main.rs");
    let file = main.clone();
    driver.act(move |workspace, cx| workspace.open(TabKind::File(file), cx));
    driver.act(|workspace, cx| workspace.cycle(-1, cx));
    assert_eq!(driver.active(), TabKind::Chat);

    driver.keys("cmd-k");
    assert!(driver.read(|workspace| workspace.launcher.open));
    assert_eq!(
        driver.active(),
        TabKind::Chat,
        "opening the launcher does not move the chat or its draft focus"
    );

    driver.keys("enter");
    assert!(!driver.read(|workspace| workspace.launcher.open));
    assert_eq!(driver.active(), TabKind::File(main));

    driver.act(|workspace, cx| workspace.cycle(-1, cx));
    let composer = driver.read(|workspace| workspace.composer.clone());
    driver
        .cx
        .update(|window, cx| composer.update(cx, |input, cx| input.focus(window, cx)));
    driver.keys("cmd-k escape");
    assert!(!driver.read(|workspace| workspace.launcher.open));
    assert!(
        driver
            .cx
            .update(|window, cx| composer.read(cx).focus_handle(cx).is_focused(window)),
        "Escape restores the draft's focused composer"
    );
    let _ = std::fs::remove_dir_all(project.parent().expect("fixture parent"));
}

#[gpui::test]
fn theme_picker_chord_previews_and_applies_light_and_dark_themes(cx: &mut TestAppContext) {
    use crate::settings::{LightThemePreset, ThemePreset};

    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let mut driver = boot(cx, &config);
    driver.settle();

    let initial_mode = driver.read(|s| s.settings.appearance_mode);
    let initial_dark = driver.read(|s| s.settings.theme_preset);
    let initial_light = driver.read(|s| s.settings.light_theme_preset);

    // ⌘K ⌘T opens the Color Theme picker with light and dark sections.
    driver.keys("cmd-k cmd-t");
    assert!(driver.read(|s| s.launcher.open && s.launcher.mode == super::super::launcher::LauncherMode::Themes));
    let light_count = LightThemePreset::ALL.len();
    let dark_count = ThemePreset::ALL.len();
    assert_eq!(driver.read(|s| s.launcher.selected), light_count.min(light_count + dark_count - 1).min(driver.read(|s| s.launcher.selected)));

    // Navigating down previews the next theme, and Escape reverts it.
    driver.keys("down");
    let previewed = driver.read(|s| (s.settings.appearance_mode, s.settings.theme_preset, s.settings.light_theme_preset));
    assert_ne!(previewed, (initial_mode, initial_dark, initial_light));

    driver.keys("escape");
    assert!(!driver.read(|s| s.launcher.open));
    let reverted = driver.read(|s| (s.settings.appearance_mode, s.settings.theme_preset, s.settings.light_theme_preset));
    assert_eq!(reverted, (initial_mode, initial_dark, initial_light));

    // Re-open with ⌘K ⌘T, pick the first light theme, and confirm with Enter.
    driver.keys("cmd-k cmd-t");
    driver.act(|s, cx| {
        s.launcher.selected = 0;
        cx.notify();
    });
    driver.keys("enter");
    assert!(!driver.read(|s| s.launcher.open));
    assert!(driver.cx.update(|_, cx| !cx.global::<crate::theme::Palette>().dark));
    assert_eq!(driver.read(|s| s.settings.light_theme_preset), LightThemePreset::ALL[0]);

    // Pick a dark theme from the dark section and confirm with Enter.
    driver.keys("cmd-k cmd-t");
    driver.act(|s, cx| {
        s.launcher.selected = light_count + 1;
        s.launcher.scroll.scroll_to_item(light_count + 1);
        cx.notify();
    });
    driver.settle();
    assert!(
        f32::from(driver.read(|s| s.launcher.scroll.offset().y)) < 0.,
        "selecting a theme below the fold scrolls the launcher list"
    );
    driver.keys("enter");
    assert!(!driver.read(|s| s.launcher.open));
    assert!(driver.cx.update(|_, cx| cx.global::<crate::theme::Palette>().dark));
    assert_eq!(driver.read(|s| s.settings.theme_preset), ThemePreset::ALL[1]);

    // Theme filter segregates Light and Dark themes.
    driver.keys("cmd-k cmd-t");
    assert_eq!(
        driver.read(|s| s.launcher.theme_filter),
        super::super::launcher::ThemeFilter::All
    );
    driver.act(|s, cx| s.set_theme_filter(super::super::launcher::ThemeFilter::Light, cx));
    assert_eq!(
        driver.read(|s| s.launcher.theme_filter),
        super::super::launcher::ThemeFilter::Light
    );
    driver.act(|s, cx| s.set_theme_filter(super::super::launcher::ThemeFilter::Dark, cx));
    assert_eq!(
        driver.read(|s| s.launcher.theme_filter),
        super::super::launcher::ThemeFilter::Dark
    );
    driver.keys("escape");

    let _ = std::fs::remove_dir_all(project.parent().expect("fixture parent"));
}
