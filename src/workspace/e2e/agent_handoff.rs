use super::{E2E, boot, fixture};
use crate::{
    agent::Event,
    model::{Block, ThreadState},
};

/// A started thread changes providers at once and can be taken back until the
/// next message. The old session cannot later overwrite the fresh provider,
/// handoff keeps both the draft and the thread's skill-policy snapshot, and
/// handing back resumes the first agent's own session.
#[gpui::test]
fn agent_handoff_undoes_keeps_context_resumes_and_ignores_stale_session_events(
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

    driver.input("continue after the handoff and explain");
    fn switch(driver: &mut super::Driver<'_>, agent: usize) {
        let workspace = driver.ws.clone();
        driver.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.request_agent_switch(agent, window, cx)
            });
        });
    }
    fn handoffs(driver: &mut super::Driver<'_>) -> usize {
        driver.read(|workspace| {
            workspace
                .current_thread()
                .unwrap()
                .blocks
                .iter()
                .filter(|block| matches!(block, Block::Handoff { .. }))
                .count()
        })
    }

    // The switch happens at once, with no dialog, and can be taken back.
    switch(&mut driver, 1);
    assert!(!driver.cx.has_pending_prompt());
    driver.wait("the replacement agent session", 30, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.agent == 1 && thread.ready && thread.undoable_hand_off() == Some("Mock A")
        })
    });
    driver.act(|workspace, cx| workspace.undo_agent_switch(cx));
    assert_eq!(handoffs(&mut driver), 0);
    driver.wait("the first agent to resume its session", 30, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.agent == 0 && thread.ready
        })
    });

    switch(&mut driver, 1);
    driver.wait("the replacement agent session", 30, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.agent == 1 && thread.ready
        })
    });
    assert_eq!(handoffs(&mut driver), 1);

    let workspace = driver.ws.clone();
    let draft = driver
        .cx
        .update(|_, app| workspace.read(app).composer.read(app).value());
    assert_eq!(draft, "continue after the handoff and explain");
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

    assert!(driver.read(|workspace| workspace.current_thread().unwrap().blocks.iter().any(|block| {
        matches!(block, Block::Handoff { brief, delta: false, .. } if brief.contains("This thread was being worked on by Mock A"))
    })));
    driver.keys("enter");
    driver.wait("the new agent to finish", 60, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.state == ThreadState::Done && thread.can_hand_off()
        })
    });
    assert!(driver.read(|workspace| workspace.current_thread().unwrap().undoable_hand_off().is_none()));

    // Handing back resumes the first agent's own session with only what's new.
    switch(&mut driver, 0);
    assert!(driver.read(|workspace| {
        matches!(
            workspace.current_thread().unwrap().blocks.last(),
            Some(Block::Handoff { delta: true, .. })
        )
    }));
    driver.wait("the first agent to resume", 30, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.agent == 0 && thread.ready
        })
    });
    assert!(driver.read(|workspace| {
        matches!(
            workspace.current_thread().unwrap().blocks.last(),
            Some(Block::Handoff { brief, .. })
                if brief.contains("You (Mock A) worked on this thread earlier")
                    && !brief.contains("Summarize the greeting.")
        )
    }));
    driver.input("back to you");
    driver.keys("enter");
    driver.wait("the resumed agent to answer", 60, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.state == ThreadState::Done && thread.undoable_hand_off().is_none()
        })
    });
    // A resumed session remembers its turns, so it gets no "couldn't reopen" notice.
    assert!(driver.read(|workspace| !workspace.current_thread().unwrap().blocks.iter().any(|block| {
        matches!(block, Block::Notice(text) if text.contains("couldn't reopen"))
    })));

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}

/// Picking another agent during a turn waits for the turn to end. With a
/// note, the current agent writes one first, and it goes in place of the
/// digest. A follow-up queued meanwhile goes to the next agent after it.
#[gpui::test]
fn switching_during_a_turn_waits_writes_a_note_and_carries_follow_ups(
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

    driver.input("Summarize the greeting.");
    driver.keys("enter");
    driver.wait("the first agent to finish", 30, |driver| {
        driver.read(|workspace| workspace.current_thread().is_some_and(|t| t.state == ThreadState::Done))
    });
    // Let the first agent edit without asking, so its turns run to the end.
    driver.act(|workspace, cx| workspace.set_setting("mode".into(), "auto".into(), cx));

    driver.input("greet the user");
    driver.keys("enter");
    driver.act(|workspace, cx| workspace.request_agent_switch_with(1, true, cx));
    driver.read(|workspace| {
        let thread = workspace.current_thread().unwrap();
        assert_eq!(thread.agent, 0, "the switch waits for the turn");
        assert!(thread.switch.as_ref().is_some_and(|s| s.agent == 1));
    });
    driver.act(|workspace, _| {
        workspace
            .current_thread_mut()
            .unwrap()
            .submit("after the switch", "after the switch".into(), false)
    });

    driver.wait("the note, then the handoff", 60, |driver| {
        driver.read(|workspace| {
            let thread = workspace.current_thread().unwrap();
            thread.agent == 1 && thread.ready
        })
    });
    driver.read(|workspace| {
        let thread = workspace.current_thread().unwrap();
        assert!(thread.blocks.iter().any(|b| matches!(b, Block::User(m) if m.text == "Write a handoff note for Mock B")));
        assert!(thread.blocks.iter().any(|b| matches!(b, Block::Handoff { note: true, brief, .. }
            if brief.contains("## Note from Mock A") && brief.contains("takes over this thread next"))));
    });
    driver.wait("the follow-up to reach the next agent", 30, |driver| {
        driver.read(|workspace| workspace.current_thread().unwrap().blocks.iter().any(|block| {
            matches!(block, Block::Text(text) if text.contains("Below is the note Mock A wrote for you"))
        }))
    });

    let _ = std::fs::remove_dir_all(project.parent().unwrap());
}
