//! 后台任务 occurrence 绑定与重复启动。

use super::*;

#[test]
#[serial]
fn missing_old_stop_does_not_bind_a_new_background_occurrence_to_the_old_task() {
    let _restore = RestoreSnapshotAtoms::empty();
    let mut state = super::make_fold_test_state();
    let execution = || peri_acp_types::session::ExecutionBinding {
        turn_id: peri_acp_types::session::TurnId::new(),
        attempt_id: peri_acp_types::identity::AttemptId::new(),
    };
    let old_execution = execution();
    let new_execution = execution();
    for (task_id, binding, body) in [
        ("old-bg-task", &old_execution, "old body"),
        ("new-bg-task", &new_execution, "new body"),
    ] {
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::BgTaskStarted(crate::kit::acp_types::BgTaskEntry {
                task_id: task_id.into(),
                kind: "agent".into(),
                summary: "worker".into(),
                started_at: String::new(),
                pid: None,
                revision: None,
                status: Some("running".into()),
                child_thread_id: None,
            }),
        );
        // The bridge does this after validating a newer origin. No old Stop arrives.
        state
            .current_turn
            .prepare_subagent_execution("same-child", binding);
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::SubagentStarted {
                agent_id: "same-child".into(),
                agent_name: "coder".into(),
                is_background: true,
                parent_tool_call_id: None,
            },
        );
        state
            .current_turn
            .bind_subagent_execution("same-child", binding);
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::TextChunk(TuiTextChunk {
                text: body.into(),
                message_id: Some(task_id.into()),
                agent_id: Some("same-child".into()),
            }),
        );
    }
    assert_eq!(
        crate::kit::bg_task_identity::task_id_for_agent_id("same-child").as_deref(),
        Some("new-bg-task")
    );
    let details = BG_LIVE_DETAIL.state();
    let details = details.read();
    let text = |id: &str| {
        details[id]
            .nested_units
            .iter()
            .filter_map(|unit| match unit {
                TuiRenderUnit::TuiAssistantBubble(body) => Some(body.text.as_str()),
                _ => None,
            })
            .collect::<String>()
    };
    assert_eq!(text("old-bg-task"), "old body");
    assert_eq!(text("new-bg-task"), "new body");
    assert_ne!(
        details["old-bg-task"].subagent_instance_id,
        details["new-bg-task"].subagent_instance_id
    );
    assert_eq!(details["old-bg-task"].status, BgLiveStatus::Running);
    assert_eq!(details["new-bg-task"].status, BgLiveStatus::Running);
    assert!(
        crate::kit::atoms::BG_TASKS
            .state()
            .read()
            .iter()
            .any(|task| task.task_id == "old-bg-task")
    );
}

#[test]
#[serial]
fn pending_owner_resets_stream_when_occurrence_changes() {
    let _restore = RestoreSnapshotAtoms::empty();
    let chunk = |text: &str| TuiTextChunk {
        text: text.into(),
        message_id: Some("msg".into()),
        agent_id: Some("child-reset".into()),
    };
    let text = || {
        let details = BG_LIVE_DETAIL.state();
        let details = details.read();
        details["child-reset"]
            .nested_units
            .iter()
            .filter_map(|unit| match unit {
                TuiRenderUnit::TuiAssistantBubble(body) => Some(body.text.clone()),
                _ => None,
            })
            .collect::<String>()
    };

    crate::kit::bg_task_live::init_pending_agent_live_detail(
        "child-reset",
        "coder",
        Some("inst-1"),
    );
    crate::kit::bg_task_live::append_bg_text_chunk("child-reset", &chunk("old"));
    crate::kit::bg_task_live::publish_pending_streams();

    // 新 occurrence：旧 Stop 丢失、旧状态仍是 Running，也必须丢弃旧正文。
    crate::kit::bg_task_live::init_pending_agent_live_detail(
        "child-reset",
        "coder",
        Some("inst-2"),
    );
    crate::kit::bg_task_live::append_bg_text_chunk("child-reset", &chunk("new"));
    crate::kit::bg_task_live::publish_pending_streams();
    assert_eq!(text(), "new");

    // 同一 occurrence 的重复 Started 不重置已累积的流。
    crate::kit::bg_task_live::init_pending_agent_live_detail(
        "child-reset",
        "coder",
        Some("inst-2"),
    );
    crate::kit::bg_task_live::append_bg_text_chunk("child-reset", &chunk("-more"));
    crate::kit::bg_task_live::publish_pending_streams();
    assert_eq!(text(), "new-more");
}

#[test]
#[serial]
fn background_started_does_not_restore_parent_loading() {
    let _restore = RestoreSnapshotAtoms::empty();
    let mut state = super::make_fold_test_state();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "background-observed".into(),
            agent_name: "worker".into(),
            is_background: true,
            parent_tool_call_id: None,
        },
    );
    assert_eq!(state.phase, SessionPhase::Idle);
    assert!(!ACP_STATE.state().read().is_loading);
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::PromptSubmitted {
            request_id: Some("live-parent".into()),
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "second-background-observed".into(),
            agent_name: "worker".into(),
            is_background: true,
            parent_tool_call_id: None,
        },
    );
    assert_eq!(state.phase, SessionPhase::PromptRunning);
    assert!(ACP_STATE.state().read().is_loading);
}

#[test]
#[serial]
fn bg_tool_duplicate_start_upgrades_input_without_restarting() {
    crate::kit::atoms::init_atoms();
    struct RestoreAtoms {
        display: Vec<crate::kit::atoms::BgDisplayEntry>,
        live: std::collections::HashMap<String, crate::kit::atoms::BgLiveDetail>,
    }
    impl Drop for RestoreAtoms {
        fn drop(&mut self) {
            *BG_DISPLAY.state().write() = self.display.clone();
            *BG_LIVE_DETAIL.state().write() = self.live.clone();
        }
    }
    let _restore = RestoreAtoms {
        display: BG_DISPLAY.state().read().clone(),
        live: BG_LIVE_DETAIL.state().read().clone(),
    };
    BG_DISPLAY
        .state()
        .write()
        .push(crate::kit::atoms::BgDisplayEntry {
            id: "task-upgrade".into(),
            linked_agent_id: Some("child-upgrade".into()),
            agent_type: "agent".into(),
            desc: "coder".into(),
            current_tool: None,
            tool_count: 0,
            is_active: true,
            is_error: false,
            created_at: std::time::Instant::now(),
            completed_at: None,
        });
    crate::kit::bg_task_live::init_agent_live_detail(
        "task-upgrade",
        "child-upgrade",
        "coder",
        None,
    );
    let mut started = TuiToolStarted {
        tool_id: "call-upgrade".into(),
        tool_name: "Shell".into(),
        input_summary: "null".into(),
        raw_input: serde_json::Value::Null,
        agent_id: Some("child-upgrade".into()),
        origin_message_id: None,
        origin_readable: None,
    };
    crate::kit::bg_task_live::handle_bg_tool_started("child-upgrade", &started, None, false);
    let started_at = BG_LIVE_DETAIL.state().read()["task-upgrade"].tool_cards[0].started_at;
    started.raw_input = serde_json::json!({"command": "pwd"});
    started.input_summary = "pwd".into();
    crate::kit::bg_task_live::handle_bg_tool_started("child-upgrade", &started, None, false);
    crate::kit::bg_task_live::handle_bg_tool_ended(
        "child-upgrade",
        &TuiToolEnded {
            images: Vec::new(),
            images_omitted: 0,
            tool_id: started.tool_id.clone(),
            output_summary: "workspace".into(),
            is_error: false,
            agent_id: started.agent_id.clone(),
        },
    );
    crate::kit::bg_task_live::handle_bg_tool_started("child-upgrade", &started, None, false);
    let live = BG_LIVE_DETAIL.state();
    let guard = live.read();
    let detail = &guard["task-upgrade"];
    assert_eq!(detail.tool_cards.len(), 1);
    assert_eq!(detail.tool_cards[0].started_at, started_at);
    let TuiRenderUnit::TuiToolCard(card) = &detail.nested_units[0] else {
        panic!("expected tool");
    };
    assert_eq!(card.input_summary, "pwd");
    assert!(!card.is_running);
    assert_eq!(card.output_summary, "workspace");
}
