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
