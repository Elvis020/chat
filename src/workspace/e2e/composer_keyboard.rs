use super::*;

fn text(d: &mut Driver<'_>) -> String {
    d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).value().to_string())
}

fn cursor(d: &mut Driver<'_>) -> usize {
    d.cx.update(|_, cx| d.ws.read(cx).composer.read(cx).cursor())
}

fn type_over(d: &mut Driver<'_>, value: &str) {
    d.keys("cmd-a");
    d.input(value);
}

#[gpui::test]
fn smart_composer_lists_keyboard_contract(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();

    d.input("Scope");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "Scope\n1. ");
    d.input("Fix scrolling");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "Scope\n1. Fix scrolling\n2. ");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "Scope\n1. Fix scrolling\n");

    type_over(&mut d, "- [x] Done");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "- [x] Done\n- [ ] ");
    type_over(&mut d, "- One");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "- One\n- ");
    type_over(&mut d, "9. Nine");
    d.keys("alt-enter");
    assert_eq!(text(&mut d), "9. Nine\n");
    type_over(&mut d, "~~~rust\n    fn demo() {}");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "~~~rust\n    fn demo() {}\n    ");

    type_over(&mut d, "Alpha\nBravo\nCharlie");
    d.keys("cmd-a");
    d.keys("cmd-shift-7");
    assert_eq!(text(&mut d), "1. Alpha\n2. Bravo\n3. Charlie");
    d.keys("cmd-down");
    d.keys("alt-shift-up");
    assert_eq!(text(&mut d), "1. Alpha\n2. Charlie\n3. Bravo");
    d.keys("alt-shift-down");
    assert_eq!(text(&mut d), "1. Alpha\n2. Bravo\n3. Charlie");

    type_over(&mut d, "9. 🦀 one\n10. two\n11. three");
    d.keys("cmd-up");
    d.keys("down");
    for _ in 0..4 {
        d.keys("right");
    }
    d.keys("alt-shift-up");
    assert_eq!(text(&mut d), "9. two\n10. 🦀 one\n11. three");
    assert_eq!(
        cursor(&mut d),
        "9. ".len(),
        "caret stays at moved multi-digit content"
    );
    assert!(d.read(|s| s.current_thread().unwrap().blocks.is_empty()));
}

#[gpui::test]
fn smart_composer_visual_keyboard_contract(cx: &mut TestAppContext) {
    use gpui::EntityInputHandler;
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.settle();
    let long = "abcdefghij ".repeat(55);
    d.input(&long);
    d.keys("cmd-down");
    let end = cursor(&mut d);
    d.keys("up");
    let previous = cursor(&mut d);
    d.keys("up");
    let prior = cursor(&mut d);
    assert!(0 < prior && prior < previous && previous < end);
    d.keys("cmd-down");
    d.keys("shift-up");
    assert_eq!(cursor(&mut d), previous);
    d.keys("shift-up");
    assert_eq!(cursor(&mut d), prior);
    d.keys("shift-down");
    assert_eq!(cursor(&mut d), previous);
    let editor = d.read(|s| s.composer.clone());
    let selected = d.cx.update(|w, cx| {
        editor.update(cx, |i, cx| {
            i.selected_text_range(false, w, cx).unwrap().range
        })
    });
    assert_eq!(selected, previous..end);
    d.keys("shift-down");
    assert_eq!(cursor(&mut d), end);
    assert_eq!(text(&mut d), long);

    let short_rows = (1..=25)
        .map(|row| format!("row {row:02}"))
        .collect::<Vec<_>>()
        .join("\n");
    type_over(&mut d, &short_rows);
    d.keys("cmd-down");
    let short_end = cursor(&mut d);
    d.keys("up");
    let short_previous = cursor(&mut d);
    assert!(
        short_previous < short_end,
        "plain up reaches the preceding short row"
    );
    d.keys("cmd-down");
    d.keys("shift-up");
    assert_eq!(cursor(&mut d), short_previous);
    for _ in 1..13 {
        d.keys("shift-up");
    }
    let row_12_end = short_rows.find("row 12").unwrap() + "row 12".len();
    assert_eq!(
        cursor(&mut d),
        row_12_end,
        "selection crosses the 12-row composer viewport"
    );
    for _ in 0..13 {
        d.keys("shift-down");
    }
    assert_eq!(cursor(&mut d), short_end);
    assert_eq!(text(&mut d), short_rows);
}

#[gpui::test]
fn smart_composer_picker_keyboard_contract(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (_project, config) = fixture();
    let mut d = boot(cx, &config);
    d.wait("mock slash commands", 10, |d| {
        d.read(|s| {
            s.current_thread()
                .is_some_and(|t| t.commands.iter().any(|(n, _)| n == "review"))
        })
    });
    d.input("/rev");
    d.keys("enter");
    assert_eq!(text(&mut d), "/review ");
    assert!(d.read(|s| s.current_thread().unwrap().blocks.is_empty()));
    type_over(&mut d, "/rev");
    d.keys("alt-enter");
    assert_eq!(text(&mut d), "/rev\n");
    type_over(&mut d, "/rev");
    d.keys("shift-enter");
    assert_eq!(text(&mut d), "/rev\n1. ");
    type_over(&mut d, "/rev");
    d.keys("tab");
    assert_eq!(text(&mut d), "/review ");
    type_over(&mut d, "/rev");
    d.keys("escape");
    d.keys("enter");
    d.wait("a submitted prompt", 5, |d| {
        d.read(|s| !s.current_thread().unwrap().blocks.is_empty())
    });
    assert_eq!(text(&mut d), "");
}

#[gpui::test]
fn smart_composer_file_picker_keyboard_contract(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|e| e.into_inner());
    let (project, config) = fixture();
    std::fs::create_dir_all(project.join("generated")).unwrap();
    for n in 0..14 {
        std::fs::write(project.join(format!("generated/{n:02}.rs")), "// indexed\n").unwrap();
    }
    let mut d = boot(cx, &config);
    d.settle();

    d.input("@");
    d.wait("file discovery", 10, |d| {
        d.read(|s| !s.mention_indexing && s.mention_index.is_some())
    });
    for _ in 0..13 {
        d.keys("down");
    }
    assert_eq!(
        d.read(|s| s.mention_selected),
        13,
        "selection passes the 12-row viewport"
    );
    d.keys("enter");
    assert_eq!(d.read(|s| s.file_mentions.borrow().len()), 1);

    d.input("@main");
    d.keys("down");
    assert_eq!(d.read(|s| s.mention_selected), 1);
    d.keys("up");
    assert_eq!(d.read(|s| s.mention_selected), 0);
    d.keys("tab");
    assert_eq!(d.read(|s| s.file_mentions.borrow().len()), 2);

    d.input("@util");
    d.keys("escape");
    assert!(d.read(|s| s.mention_dismissed));
    assert!(
        text(&mut d).ends_with("@util"),
        "escape keeps the query in the draft"
    );
}
