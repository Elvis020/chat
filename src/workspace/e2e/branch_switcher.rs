use super::{E2E, boot, fixture, sh};
use crate::workspace::Side;
use gpui::{Modifiers, px, size};
use std::time::Duration;

/// The Changes-panel branch chip drives the normal searchable menu. It creates
/// from the selected checkout, tracks an exact remote on Return, and leaves an
/// occupied worktree branch disabled.
#[gpui::test]
fn branch_switcher_creates_tracks_remote_and_gates_occupied_branches(
    cx: &mut gpui::TestAppContext,
) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let origin = project.parent().unwrap().join("branch-switcher-origin.git");
    let remote_seed = project
        .parent()
        .unwrap()
        .join("branch-switcher-remote-seed");
    sh(
        &project,
        &["git", "init", "--bare", "-q", origin.to_str().unwrap()],
    );
    sh(
        &project,
        &["git", "remote", "add", "origin", origin.to_str().unwrap()],
    );
    sh(
        &project,
        &["git", "push", "-q", "origin", "HEAD:refs/heads/main"],
    );
    sh(
        &project,
        &[
            "git",
            "-C",
            origin.to_str().unwrap(),
            "symbolic-ref",
            "HEAD",
            "refs/heads/main",
        ],
    );
    sh(
        &project,
        &[
            "git",
            "clone",
            "-q",
            origin.to_str().unwrap(),
            remote_seed.to_str().unwrap(),
        ],
    );
    sh(&remote_seed, &["git", "config", "user.name", "Test"]);
    sh(
        &remote_seed,
        &["git", "config", "user.email", "test@example.com"],
    );
    std::fs::write(remote_seed.join("remote-only.txt"), "remote commit\n").unwrap();
    sh(&remote_seed, &["git", "add", "remote-only.txt"]);
    sh(&remote_seed, &["git", "commit", "-q", "-m", "remote-only"]);
    sh(
        &remote_seed,
        &["git", "push", "-q", "origin", "HEAD:refs/heads/remote-only"],
    );
    sh(&project, &["git", "fetch", "-q", "origin"]);
    sh(
        &project,
        &[
            "git",
            "switch",
            "-q",
            "-c",
            "qa/native-branch-with-a-very-long-name",
        ],
    );
    sh(&project, &["git", "branch", "occupied"]);
    let occupied = project.parent().unwrap().join("occupied-worktree");
    sh(
        &project,
        &[
            "git",
            "worktree",
            "add",
            "-q",
            occupied.to_str().unwrap(),
            "occupied",
        ],
    );

    let mut driver = boot(cx, &config);
    driver.act(|workspace, cx| {
        workspace.side_open = true;
        workspace.side = Side::Changes;
        workspace.refresh_git(cx);
    });
    driver.wait("the Changes branch switcher", 10, |driver| {
        driver.cx.debug_bounds("git-branch-switcher").is_some()
    });

    // At the default 300px sidebar width, a long branch gives up its label
    // before the persistent graph and stash controls are allowed to clip.
    driver.cx.simulate_resize(size(px(960.), px(700.)));
    driver.settle();
    let (branch, graph, stash) = (
        driver.cx.debug_bounds("git-branch-switcher").unwrap(),
        driver.cx.debug_bounds("show-history-summary").unwrap(),
        driver.cx.debug_bounds("stash-summary").unwrap(),
    );
    assert!(
        branch.right() <= graph.left(),
        "the branch chip yields before the graph action"
    );
    assert!(
        graph.right() <= stash.left(),
        "the graph action remains before stash"
    );
    assert!(
        stash.size.width >= px(22.) && stash.size.height >= px(22.),
        "stash keeps its hit target"
    );

    // Create a branch through the normal panel's searchable menu.
    let switcher = driver.cx.debug_bounds("git-branch-switcher").unwrap();
    driver
        .cx
        .simulate_click(switcher.center(), Modifiers::none());
    driver.settle();
    driver.input("created-from-panel");
    driver.keys("enter");
    driver.wait("the created branch checkout", 10, |driver| {
        driver.read(|workspace| {
            workspace
                .git_snapshot()
                .is_some_and(|snapshot| snapshot.branch == "created-from-panel")
        })
    });

    // An exact remote result comes before Create, so Return tracks its remote
    // commit instead of creating a same-named branch from the current HEAD.
    std::thread::sleep(Duration::from_millis(450));
    let switcher = driver.cx.debug_bounds("git-branch-switcher").unwrap();
    driver
        .cx
        .simulate_click(switcher.center(), Modifiers::none());
    driver.settle();
    driver.input("remote-only");
    driver.keys("enter");
    driver.wait("the tracked remote branch", 10, |driver| {
        driver.read(|workspace| {
            !workspace.git_busy
                && workspace
                    .git_snapshot()
                    .is_some_and(|snapshot| snapshot.branch == "remote-only")
        })
    });
    driver.read(|workspace| {
        assert!(
            workspace.git_errors.is_empty(),
            "{:?}",
            workspace.git_errors
        );
        assert_eq!(workspace.git_snapshot().unwrap().branch, "remote-only");
    });
    assert_eq!(
        std::process::Command::new("git")
            .args(["config", "--get", "branch.remote-only.remote"])
            .current_dir(&project)
            .output()
            .unwrap()
            .stdout,
        b"origin\n"
    );
    assert_eq!(
        std::process::Command::new("git")
            .args(["config", "--get", "branch.remote-only.merge"])
            .current_dir(&project)
            .output()
            .unwrap()
            .stdout,
        b"refs/heads/remote-only\n"
    );
    assert_eq!(
        std::process::Command::new("git")
            .args(["rev-parse", "HEAD"])
            .current_dir(&project)
            .output()
            .unwrap()
            .stdout,
        std::process::Command::new("git")
            .args(["rev-parse", "origin/remote-only"])
            .current_dir(&project)
            .output()
            .unwrap()
            .stdout,
        "Return checked out the remote commit"
    );

    // The occupied branch is present in the selected repository snapshot, but
    // Enter cannot switch to it because its menu entry is disabled.
    std::thread::sleep(Duration::from_millis(450));
    let branch = driver.read(|workspace| workspace.git_snapshot().unwrap().branch.clone());
    let switcher = driver.cx.debug_bounds("git-branch-switcher").unwrap();
    driver
        .cx
        .simulate_click(switcher.center(), Modifiers::none());
    driver.settle();
    driver.input("occupied");
    driver.keys("enter");
    assert_eq!(
        driver.read(|workspace| workspace.git_snapshot().unwrap().branch.clone()),
        branch
    );
    driver.read(|workspace| {
        let snapshot = workspace.git_snapshot().unwrap();
        assert_eq!(snapshot.root, project);
        assert!(
            snapshot
                .local_branches
                .contains(&"created-from-panel".to_string())
        );
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
