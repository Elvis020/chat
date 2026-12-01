use super::{Driver, E2E, boot, config_for};
use crate::remote::Incoming;

fn sent(driver: &mut Driver, conn: u64, kind: &str) -> Vec<serde_json::Value> {
    driver.read(|workspace| {
        workspace
            .remote
            .log
            .borrow()
            .iter()
            .filter(|(connection, _)| *connection == conn)
            .filter_map(|(_, line)| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter(|message| message["type"] == kind)
            .collect()
    })
}

/// A phone cannot use the control protocol before the Mac has accepted its
/// matching pairing code. A remotely created thread keeps the project skill
/// policy that applied when it was created.
#[gpui::test]
fn pairing_gate_and_remote_thread_skill_snapshot(cx: &mut gpui::TestAppContext) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let base = std::env::temp_dir().join(format!("chat-remote-e2e-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    let project = base.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let project = std::fs::canonicalize(&project).unwrap();
    let config = config_for(&base, &project);
    let mut driver = boot(cx, &config);
    let disabled_skill = project.join("skills/private/SKILL.md");

    driver.act(|workspace, cx| {
        workspace
            .settings
            .project_disabled_skills
            .insert(project.clone(), vec![disabled_skill.clone()]);
        workspace.attach_test_remote();
        workspace.start_pairing(cx);
    });

    let secret = driver.read(|workspace| workspace.remote.pairing_secret().unwrap());
    driver.act(|workspace, cx| {
        workspace.remote_incoming(
            Incoming::Hello {
                conn: 7,
                device: "unpaired".into(),
                name: "Unpaired phone".into(),
                secret: Some("wrong".into()),
            },
            cx,
        );
    });
    assert_eq!(sent(&mut driver, 7, "rejected").len(), 1);

    driver.act(|workspace, cx| {
        workspace.remote_incoming(
            Incoming::Hello {
                conn: 1,
                device: "phone".into(),
                name: "Test phone".into(),
                secret: Some(secret),
            },
            cx,
        );
        workspace.remote_incoming(
            Incoming::Line {
                conn: 1,
                line: serde_json::json!({"type": "view"}).to_string(),
            },
            cx,
        );
    });
    assert!(sent(&mut driver, 1, "pairing").len() == 1);
    assert!(
        sent(&mut driver, 1, "projects").is_empty(),
        "pairing is an explicit Mac-side gate"
    );

    driver.act(|workspace, cx| workspace.end_pairing(true, cx));
    let key = project.display().to_string();
    driver.act(|workspace, cx| {
        workspace.remote_incoming(
            Incoming::Line {
                conn: 1,
                line: serde_json::json!({"type": "new_thread", "project": key, "text": ""})
                    .to_string(),
            },
            cx,
        );
    });
    let id = sent(&mut driver, 1, "created")[0]["thread"]
        .as_u64()
        .unwrap() as usize;
    assert_eq!(
        driver.read(|workspace| {
            workspace
                .projects
                .iter()
                .flat_map(|project| &project.threads)
                .find(|thread| thread.id == id)
                .unwrap()
                .disabled_skills
                .clone()
        }),
        vec![disabled_skill],
    );
    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
