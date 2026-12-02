use super::{E2E, TabKind, TestAppContext, boot, fixture};
use crate::{canvas, worktree_tool::PrototypeCall};

#[gpui::test]
fn opens_a_project_prototype_from_the_launcher_and_ignores_unknown_chats(cx: &mut TestAppContext) {
    let _guard = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let path = canvas::create(&project, "Sign-in flow", canvas::Platform::Mobile).unwrap();
    let mut driver = boot(cx, &config);
    driver.settle();
    let workspace = driver.ws.clone();

    let result = driver.cx.update(|window, cx| {
        workspace.update(cx, |s, cx| {
            s.on_prototype_call(
                usize::MAX,
                PrototypeCall::Open {
                    canvas: "Sign-in flow".into(),
                },
                window,
                cx,
            )
        })
    });
    assert!(result.is_err());
    assert_eq!(driver.active(), TabKind::Chat);

    driver.input("Draft stays here");
    driver.keys("cmd-k");
    driver.input("prototypes");
    driver.keys("enter");
    assert!(driver.cx.debug_bounds("menu").is_some());
    driver.keys("down enter");
    assert_eq!(driver.active(), TabKind::Prototype(path));
    let draft = driver
        .cx
        .update(|_, cx| workspace.read(cx).composer.read(cx).value());
    assert_eq!(draft.as_ref(), "Draft stays here");

    let created = driver
        .cx
        .update(|window, cx| {
            workspace.update(cx, |s, cx| {
                let thread = s.current_thread().unwrap().id;
                s.on_prototype_call(
                    thread,
                    PrototypeCall::Create {
                        name: "Account settings".into(),
                        platform: "web".into(),
                    },
                    window,
                    cx,
                )
            })
        })
        .unwrap();
    let new_path = canvas::find(&project, "Account settings").unwrap();
    assert!(created.contains(&new_path.display().to_string()));
    assert_eq!(driver.active(), TabKind::Prototype(new_path));
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
