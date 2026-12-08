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

#[gpui::test]
fn command_enter_interrupts_non_steering_agents_and_composer_clicks_keep_focus_and_unlock_queue(
    cx: &mut gpui::TestAppContext,
) {
    use crate::model::Block;
    use gpui::{Focusable as _, Modifiers, point, px};

    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "projects": [project],
            "agents": [{ "name": "GeminiMock", "command": "python3", "args": [mock, "--no-steering"] }],
        })
        .to_string(),
    )
    .unwrap();
    let mut driver = boot(cx, &config);
    driver.settle();

    let composer_focused = |driver: &mut super::Driver<'_>| {
        let ws = driver.ws.clone();
        driver.cx.update(|window, cx| {
            ws.read(cx).composer.read(cx).focus_handle(cx).is_focused(window)
        })
    };
    let selector_bounds = |driver: &mut super::Driver<'_>, name: String| {
        driver.cx.debug_bounds(Box::leak(name.into_boxed_str()))
    };

    // 1. Clicking empty padding in the composer card focuses the input without opening popovers.
    let ws = driver.ws.clone();
    driver.cx.update(|window, cx| ws.update(cx, |s, _| s.focus.focus(window)));
    driver.settle();
    assert!(!composer_focused(&mut driver));
    let card = driver.cx.debug_bounds("composer-card").expect("composer card bounds");
    let padding_point = point(card.left() + px(8.), card.top() + px(6.));
    driver.cx.simulate_click(padding_point, Modifiers::none());
    driver.settle();
    assert!(composer_focused(&mut driver), "clicking composer card padding focuses the input");
    assert!(driver.read(|s| !s.effort_open && s.popup.is_none()));

    // 2. Command-Enter on an idle thread sends normally.
    driver.input("first task via cmd-enter");
    driver.keys("cmd-enter");
    driver.wait("first turn awaiting permission", 60, |driver| {
        driver.read(|s| s.current_thread().is_some_and(|t| t.awaiting_user() && !t.supports_steering))
    });
    assert!(composer_focused(&mut driver), "composer stays focused after cmd-enter");

    // 3. Mouse-clicking the Queue button submits and keeps input focus.
    driver.input("queued via button");
    driver.settle();
    let send_btn = driver.cx.debug_bounds("send").expect("Queue button bounds");
    driver.cx.simulate_click(send_btn.center(), Modifiers::none());
    driver.settle();
    assert!(composer_focused(&mut driver), "clicking Queue keeps composer focused");
    let first_id = driver.read(|s| s.current_thread().unwrap().queued[0].id);

    // 4. Clicking Save button on an edited queued message commits without Blur discarding it.
    let text_bounds = selector_bounds(&mut driver, format!("queued-text-{first_id}"))
        .expect("queued text bounds");
    driver.cx.simulate_click(text_bounds.center(), Modifiers::none());
    driver.settle();
    let ws = driver.ws.clone();
    driver.cx.update(|window, cx| {
        ws.update(cx, |s, cx| {
            let (_, _, editor) = s.queue_edit.clone().unwrap();
            editor.update(cx, |i, cx| i.set_value("queued via button, saved", window, cx));
        });
    });
    driver.settle();
    let save_btn = selector_bounds(&mut driver, format!("queued-save-{first_id}"))
        .expect("queued Save button bounds");
    driver.cx.simulate_click(save_btn.center(), Modifiers::none());
    driver.settle();
    assert!(driver.read(|s| s.queue_edit.is_none()));
    assert_eq!(
        driver.read(|s| s.current_thread().unwrap().queued[0].shown.to_string()),
        "queued via button, saved"
    );
    assert!(composer_focused(&mut driver), "Save returns focus to composer");

    // 5. Clicking a queued item to edit and then clicking back into composer padding unlocks the queue.
    let text_bounds = selector_bounds(&mut driver, format!("queued-text-{first_id}"))
        .expect("queued text bounds");
    driver.cx.simulate_click(text_bounds.center(), Modifiers::none());
    driver.settle();
    assert!(driver.read(|s| s.queue_edit.is_some() && s.current_thread().unwrap().queued[0].editing));
    let card = driver.cx.debug_bounds("composer-card").expect("composer card bounds");
    driver.cx.simulate_click(point(card.right() - px(180.), card.bottom() - px(16.)), Modifiers::none());
    driver.settle();
    assert!(
        driver.read(|s| s.queue_edit.is_none() && !s.current_thread().unwrap().queued[0].editing),
        "blurring queue_edit back to composer unlocks the queue"
    );
    assert!(composer_focused(&mut driver));

    // 6. On an agent without native steering, Command-Enter interrupts the running turn and sends immediately.
    driver.input("urgent interrupt task");
    driver.keys("cmd-enter");
    driver.wait("interrupted turn replaced by urgent task", 60, |driver| {
        driver.read(|s| {
            s.current_thread().is_some_and(|t| {
                t.blocks.iter().any(|b| matches!(b, Block::User(m) if m.text.as_ref() == "urgent interrupt task"))
                    && t.awaiting_user()
            })
        })
    });
    assert_eq!(
        driver.read(|s| s.current_thread().unwrap().queued.len()),
        1,
        "earlier queued follow-up stays behind the urgent interrupt"
    );

    // 7. Clicking Interrupt & send on the remaining queued item cancels the turn and dispatches it immediately.
    let interrupt_btn = selector_bounds(&mut driver, format!("queued-interrupt-{first_id}"))
        .expect("Interrupt & send button shown for non-steering agent");
    driver.cx.simulate_click(interrupt_btn.center(), Modifiers::none());
    driver.wait("queued item dispatched after interrupt", 60, |driver| {
        driver.read(|s| {
            s.current_thread().is_some_and(|t| {
                t.queued.is_empty()
                    && t.blocks.iter().any(|b| matches!(b, Block::User(m) if m.text.as_ref() == "queued via button, saved"))
            })
        })
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
