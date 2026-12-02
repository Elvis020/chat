use super::{E2E, boot, fixture};
use crate::{
    agent::Event,
    model::{Block, ThreadState},
};

/// A started thread changes providers only after an explicit confirmation. The
/// old session cannot later overwrite the fresh provider, and handoff keeps
/// both the draft and the thread's skill-policy snapshot.
#[gpui::test]
fn confirmed_agent_handoff_keeps_context_and_ignores_stale_session_events(
    cx: &mut gpui::TestAppContext,
) {
    let _one = E2E.lock().unwrap_or_else(|error| error.into_inner());
    let (project, config) = fixture();
    let mock = concat!(env!("CARGO_MANIFEST_DIR"), "/scripts/mock-agent.py");
    std::fs::write(
        config.join("settings.json"),
        serde_json::json!({
            "projects": [project],
            "agents": [
                { "name": "Mock A", "command": "python3", "args": [mock] },
                { "name": "Mock B", "command": "python3", "args": [mock] }
            ],
        })
        .to_string(),
    )
    .unwrap();
    let mut driver = boot(cx, &config);
    let skill = project.join(".agents/skills/private/SKILL.md");

    driver.act(|workspace, _| {
        workspace.current_thread_mut().unwrap().disabled_skills = vec![skill.clone()];
    });
    driver.input("Summarize the greeting.");
    driver.keys("enter");
    driver.wait("the first agent to finish", 30, |driver| {
        driver.read(|workspace| {
            workspace
                .current_thread()
                .is_some_and(|thread| thread.state == ThreadState::Done)
        })
    });

    driver.input("continue after the handoff");
    let workspace = driver.ws.clone();
    driver.cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.request_agent_switch(1, window, cx)
        });
    });
    assert!(driver.cx.has_pending_prompt());
    driver.cx.simulate_prompt_answer("Cancel");
    driver.settle();
    assert_eq!(
        driver.read(|workspace| workspace.current_thread().unwrap().agent),
        0
    );

    let workspace = driver.ws.clone();
    driver.cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.request_agent_switch(1, window, cx)
        });
    });
    driver.cx.simulate_prompt_answer("Hand off");
    driver.wait("the replacement agent session", 30, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.agent == 1
                && thread.ready
                && thread
                    .blocks
                    .iter()
                    .any(|block| matches!(block, Block::Handoff { .. }))
        })
    });

    let workspace = driver.ws.clone();
    let draft = driver
        .cx
        .update(|_, app| workspace.read(app).composer.read(app).value());
    assert_eq!(draft, "continue after the handoff");
    let (id, generation) = driver.read(|workspace| {
        let thread = workspace.current_thread().unwrap();
        assert_eq!(thread.disabled_skills, vec![skill.clone()]);
        (thread.id, thread.session.as_ref().unwrap().generation)
    });
    driver.act(|workspace, cx| {
        workspace.on_event(id, generation.wrapping_sub(1), Event::Closed(None), cx)
    });
    assert!(
        driver.read(|workspace| workspace.current_thread().unwrap().state != ThreadState::Failed)
    );

    driver.keys("enter");
    driver.wait("the new agent to receive the handoff prompt", 30, |driver| {
        driver.read(|workspace| workspace.current_thread().unwrap().blocks.iter().any(|block| {
            matches!(block, Block::Text(text) if text.contains("This thread was being worked on by Mock A"))
        }))
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
