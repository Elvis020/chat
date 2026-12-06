use super::{E2E, boot, fixture};

/// Follow-ups sent during a turn wait in a tray on top of the composer.
/// Each can be edited in place, which holds it back, and the queue can be
/// reordered and trimmed.
#[gpui::test]
fn queued_follow_ups_sit_above_the_composer_and_can_be_edited_moved_and_deleted(
    cx: &mut gpui::TestAppContext,
) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "projects": [project],
            "agents": [{ "name": "Mock", "command": "python3", "args": [mock] }],
        })
        .to_string(),
    )
    .unwrap();
    let mut driver = boot(cx, &config);
    fn queue(driver: &mut super::Driver<'_>) -> Vec<String> {
        driver.read(|workspace| {
            workspace.current_thread().unwrap().queued.iter().map(|m| m.shown.to_string()).collect()
        })
    }
    fn id(driver: &mut super::Driver<'_>, text: &str) -> u64 {
        driver.read(|workspace| {
            workspace.current_thread().unwrap().queued.iter().find(|m| m.shown == text).unwrap().id
        })
    }

    // The mock stops to ask before its edit, so the turn stays running.
    driver.input("greet the user");
    driver.keys("enter");
    driver.wait("the permission request", 60, |driver| {
        driver.read(|workspace| workspace.current_thread().is_some_and(|t| t.awaiting_user()))
    });
    for text in ["first", "second", "third"] {
        driver.input(text);
        driver.keys("enter");
    }
    driver.settle();
    assert_eq!(queue(&mut driver), ["first", "second", "third"]);
    assert!(driver.cx.debug_bounds("queue-tray").is_some(), "the tray is drawn");

    // Edit the middle one in place; Enter saves it.
    let second = id(&mut driver, "second");
    let workspace = driver.ws.clone();
    driver.cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.edit_queued(second, window, cx);
            let (_, _, editor) = workspace.queue_edit.clone().unwrap();
            editor.update(cx, |input, cx| input.set_value("second, edited", window, cx));
        })
    });
    driver.settle();
    driver.keys("enter");
    driver.settle();
    driver.read(|workspace| assert!(workspace.queue_edit.is_none()));
    assert_eq!(queue(&mut driver), ["first", "second, edited", "third"]);

    // Escape leaves a message as it was.
    let workspace = driver.ws.clone();
    driver.cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.edit_queued(second, window, cx);
            let (_, _, editor) = workspace.queue_edit.clone().unwrap();
            editor.update(cx, |input, cx| input.set_value("thrown away", window, cx));
        })
    });
    driver.settle();
    driver.keys("escape");
    driver.settle();
    assert_eq!(queue(&mut driver), ["first", "second, edited", "third"]);
    assert!(driver.read(|workspace| workspace.current_thread().unwrap().state.busy()), "escape didn't stop the turn");

    // Drag the last onto the first, move one down, then delete one.
    let (first, third) = (id(&mut driver, "first"), id(&mut driver, "third"));
    driver.act(|workspace, cx| workspace.drop_queued(third, first, cx));
    assert_eq!(queue(&mut driver), ["third", "first", "second, edited"]);
    driver.act(|workspace, cx| workspace.shift_queued(first, Some(1), cx));
    assert_eq!(queue(&mut driver), ["third", "second, edited", "first"]);
    driver.act(|workspace, cx| workspace.shift_queued(first, None, cx));
    assert_eq!(queue(&mut driver), ["first", "third", "second, edited"]);
    driver.act(|workspace, cx| workspace.remove_queued(third, cx));
    assert_eq!(queue(&mut driver), ["first", "second, edited"]);
    assert!(driver.read(|workspace| workspace.current_thread().unwrap().state.busy()), "nothing was sent early");

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
