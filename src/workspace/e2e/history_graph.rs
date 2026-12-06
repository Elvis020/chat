use super::{E2E, TabKind, boot, fixture, sh};
use crate::workspace::Side;
use gpui::Modifiers;

/// The Changes panel opens the native graph for the selected checkout, then a
/// commit row loads its full detail and first changed file.
#[gpui::test]
fn changes_panel_opens_commit_graph_and_commit_detail(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    sh(&project, &["git", "add", "src/main.rs"]);
    sh(
        &project,
        &[
            "git",
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "commit",
            "-qm",
            "change main",
        ],
    );

    let mut driver = boot(cx, &config);
    driver.act(|workspace, cx| {
        workspace.side_open = true;
        workspace.side = Side::Changes;
        workspace.refresh_git(cx);
    });
    driver.wait("the commit graph action", 10, |driver| {
        driver.cx.debug_bounds("show-history-summary").is_some()
    });

    let action = driver.cx.debug_bounds("show-history-summary").unwrap();
    driver.cx.simulate_click(action.center(), Modifiers::none());
    driver.settle();
    driver.wait(
        "the commit graph",
        10,
        |driver| matches!(driver.active(), TabKind::Commits(root) if root == project),
    );
    driver.wait("the first graph row", 10, |driver| {
        driver.cx.debug_bounds("commit-row:0").is_some()
    });

    let row = driver.cx.debug_bounds("commit-row:0").unwrap();
    driver.cx.simulate_click(row.center(), Modifiers::none());
    driver.settle();
    driver.wait("the selected commit's files", 10, |driver| {
        driver.read(|workspace| {
            let history = workspace.histories.get(&project).unwrap();
            history
                .selected
                .as_ref()
                .and_then(|sha| history.details.get(sha))
                .is_some_and(|detail| detail.as_ref().is_ok_and(|detail| !detail.files.is_empty()))
        })
    });
    driver.read(|workspace| {
        let history = workspace.histories.get(&project).unwrap();
        assert!(
            history.file.is_some(),
            "the first changed file is selected for its diff"
        );
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

#[gpui::test]
fn graph_fetch_failure_is_visible_in_the_graph_tab(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    sh(
        &project,
        &[
            "git",
            "remote",
            "add",
            "origin",
            "file:///definitely-not-a-repository",
        ],
    );

    let mut driver = boot(cx, &config);
    driver.act(|workspace, cx| workspace.open_history(project.clone(), cx));
    driver.wait(
        "the graph",
        10,
        |driver| matches!(driver.active(), TabKind::Commits(root) if root == project),
    );
    driver.act(|workspace, cx| workspace.fetch_history(&project, cx));
    driver.wait("the graph fetch error", 10, |driver| {
        driver.cx.debug_bounds("history-fetch-error").is_some()
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
