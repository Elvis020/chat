use super::*;
use crate::model::Block;
use gpui::EntityInputHandler;

fn composer_text(d: &mut Driver<'_>) -> String {
    d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value().to_string())
}

fn composer_selection(d: &mut Driver<'_>) -> std::ops::Range<usize> {
    let editor = d.cx.update(|_, cx| d.ws.read(cx).composer.clone());
    d.cx.update(|window, cx| {
        editor.update(cx, |input, cx| {
            input.selected_text_range(false, window, cx).unwrap().range
        })
    })
}

fn select_thread(d: &mut Driver<'_>, index: usize) {
    let ws = d.ws.clone();
    d.cx.update(|_, cx| ws.update(cx, |workspace, cx| workspace.select_thread(index, cx)));
    d.settle();
}

#[gpui::test]
fn composer_drafts_keep_live_editors_across_rapid_thread_switches(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    // Seed the base outside history. The subsequent keyboard edit has one
    // deterministic undo step regardless of the native typing-group timer.
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            workspace.composer.update(cx, |input, cx| {
                input.set_value("draft A", window, cx);
                input.set_cursor_position(
                    super::super::chat::lsp_position("draft A", "draft A".len()),
                    window,
                    cx,
                );
            });
        });
    });
    d.settle();
    let first = d.read(|s| s.current_thread().unwrap().id);
    d.keys("shift-left");
    let caret =
        d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).cursor());
    let selection = composer_selection(&mut d);

    // Do not render between the two changes: the visible editor is still A
    // while B has already been requested.
    d.act(|workspace, cx| {
        workspace.start_thread(cx);
        workspace.start_thread(cx);
    });
    assert_eq!(composer_text(&mut d), "");
    let ids = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .map(|thread| thread.id)
            .collect::<Vec<_>>()
    });
    assert_eq!(
        ids.len(),
        3,
        "new threads must not reuse a drafted or pending blank"
    );
    assert_eq!(
        ids.iter().collect::<std::collections::HashSet<_>>().len(),
        3
    );

    let second_index = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|thread| thread.id == ids[1])
            .unwrap()
    });
    select_thread(&mut d, second_index);
    d.input("draft B");
    d.keys("cmd-z");
    assert_eq!(
        composer_text(&mut d),
        "",
        "B's keyboard undo must not read A's history"
    );

    let first_index = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|thread| thread.id == first)
            .unwrap()
    });
    select_thread(&mut d, first_index);
    assert_eq!(composer_text(&mut d), "draft A");
    assert_eq!(
        d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).cursor()),
        caret
    );
    assert_eq!(
        composer_selection(&mut d),
        selection,
        "selection stays with A's editor"
    );

    d.input("!");
    assert_eq!(composer_text(&mut d), "draft !");
    let third_index = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|thread| thread.id == ids[0])
            .unwrap()
    });
    select_thread(&mut d, third_index);
    d.keys("cmd-z");
    assert_eq!(composer_text(&mut d), "", "C has no undo entry from A");
    let first_index = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|thread| thread.id == first)
            .unwrap()
    });
    select_thread(&mut d, first_index);
    d.keys("cmd-z");
    assert_eq!(
        composer_text(&mut d),
        "draft A",
        "A's keyboard undo remains with A"
    );

    d.keys("cmd-n");
    d.settle();
    let focused = d.cx.update(|window, cx| {
        d.ws.read(cx)
            .composer
            .read(cx)
            .focus_handle(cx)
            .is_focused(window)
    });
    assert!(focused, "New Thread hands keys to its newly created editor");
}

#[gpui::test]
fn submit_before_the_next_frame_never_routes_the_previous_draft(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.input("A private draft");
    let attachment =
        super::super::mentions::path_mention(std::path::Path::new("/tmp/a-private.txt"), None);
    let token = attachment.token.clone();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            workspace.insert_mention(attachment, window, cx)
        });
    });
    d.settle();
    let a = d.read(|s| s.current_thread().unwrap().id);

    // This mirrors a keyboard/button submit delivered in the same turn as a
    // thread selection, before render has swapped the visible editor.
    let ws = d.ws.clone();
    let b = d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            workspace.start_thread(cx);
            let b = workspace.current_thread().unwrap().id;
            workspace.submit(&super::super::Submit, window, cx);
            b
        })
    });
    d.settle();
    let b_has_blocks = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .find(|thread| thread.id == b)
            .unwrap()
            .blocks
            .is_empty()
    });
    assert!(b_has_blocks, "B must not receive A's text or attachment");

    let a_index = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|thread| thread.id == a)
            .unwrap()
    });
    select_thread(&mut d, a_index);
    let restored = composer_text(&mut d);
    assert!(restored.contains("A private draft"));
    assert!(
        restored.contains(&token),
        "A retains its attachment identity"
    );
}

#[gpui::test]
fn consecutive_same_frame_submits_clear_each_owning_draft(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    d.input("send A");
    let ws = d.ws.clone();
    let (a, b) = d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            let a = workspace.current_thread().unwrap().id;
            workspace.submit(&super::super::Submit, window, cx);
            workspace.start_thread(cx);
            workspace.activate_pending_draft(window, cx);
            let b = workspace.current_thread().unwrap().id;
            workspace
                .composer
                .update(cx, |input, cx| input.set_value("send B", window, cx));
            workspace.submit(&super::super::Submit, window, cx);
            (a, b)
        })
    });
    d.settle();

    let sent = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .map(|thread| {
                (
                    thread.id,
                    thread
                        .blocks
                        .iter()
                        .filter_map(|block| match block {
                            Block::User(message) => Some(message.text.to_string()),
                            _ => None,
                        })
                        .collect::<Vec<_>>(),
                )
            })
            .collect::<std::collections::HashMap<_, _>>()
    });
    assert!(sent[&a].iter().any(|text| text.contains("send A")));
    assert!(sent[&b].iter().any(|text| text.contains("send B")));
    assert_eq!(
        composer_text(&mut d),
        "",
        "B is immediately ready to retype"
    );

    let a_index = d.read(|s| {
        s.current_project()
            .threads
            .iter()
            .position(|thread| thread.id == a)
            .unwrap()
    });
    select_thread(&mut d, a_index);
    assert_eq!(
        composer_text(&mut d),
        "",
        "A was also cleared before the frame rendered"
    );
}

#[gpui::test]
fn composer_chip_undo_restores_metadata_and_duplicate_labels_follow_their_tokens(
    cx: &mut TestAppContext,
) {
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let first =
        super::super::mentions::path_mention(std::path::Path::new("/tmp/one/main.rs"), None);
    let second =
        super::super::mentions::path_mention(std::path::Path::new("/tmp/two/main.rs"), None);
    assert_eq!(first.label, second.label);
    assert_ne!(first.token, second.token);

    let ws = d.ws.clone();
    let one = first.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            workspace.insert_mention(one, window, cx)
        });
    });
    d.settle();
    d.keys("cmd-z");
    assert_eq!(composer_text(&mut d), "");
    d.keys("cmd-shift-z");
    assert!(composer_text(&mut d).contains(&first.token));

    let ws = d.ws.clone();
    let two = second.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            workspace.insert_mention(two, window, cx)
        });
    });
    d.settle();
    let ws = d.ws.clone();
    d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            let text = format!("{} then {}", second.token, first.token);
            workspace
                .composer
                .update(cx, |input, cx| input.set_value(text, window, cx));
        });
    });
    d.settle();
    d.cx.update(|window, cx| {
        ws.update(cx, |workspace, cx| {
            workspace.submit(&super::super::Submit, window, cx)
        });
    });
    d.settle();

    let sent = d.read(|s| {
        s.current_thread()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::User(message) => Some(message.text.to_string()),
                _ => None,
            })
            .unwrap()
    });
    assert!(sent.contains("main.rs"));
    let shown = d.read(|s| {
        s.current_thread()
            .unwrap()
            .blocks
            .iter()
            .find_map(|block| match block {
                Block::User(message) => Some(message.text.to_string()),
                _ => None,
            })
            .unwrap()
    });
    assert!(!shown.contains('\u{2060}'));
}
