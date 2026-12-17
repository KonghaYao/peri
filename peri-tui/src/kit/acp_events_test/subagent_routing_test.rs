use super::AcpEventData;
use super::BridgeState;
use super::CurrentTurn;
use super::SessionPhase;

use super::TuiRenderUnit;

use super::serial;

#[must_use]
fn make_state(phase: SessionPhase, variant: u8) -> BridgeState {
    BridgeState {
        child_runs: Default::default(),
        variant,
        committed: im::Vector::new(),
        current_turn: CurrentTurn::new(),
        phase,
        popup_kind: None,
        generation: 0,
        active_session_id: String::new(),
        compact_just_completed: false,
        last_submitted_text: None,
        last_pushed_text_len: 0,
        last_pushed_reasoning_len: 0,
        last_successful_todos: None,
        todo_baseline_sequence: None,
        next_todo_sequence: 0,
        todo_call_inputs: std::collections::HashMap::new(),
        turn_generation: 0,
        last_prompt_generation: 0,
        current_request_id: None,
        pending_cache_usage: None,
        publication_intent: Default::default(),
        folded_history: Default::default(),
        window: Default::default(),
    }
}

#[test]
#[serial]
fn test_dispatch_subagent_streaming_updates_current_turn_group() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "agent-1".into(),
            agent_name: "researcher".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "child text".into(),
            message_id: None,
            agent_id: Some("agent-1".into()),
        }),
    );

    let current_turn = state.current_turn.view_models().clone();
    assert_eq!(current_turn.len(), 1);
    match &current_turn[0] {
        TuiRenderUnit::TuiSubAgentGroup(group) => {
            assert_eq!(group.agent_id, "agent-1");
            assert_eq!(group.view_models.len(), 1);
        }
        other => panic!("expected TuiSubAgentGroup, got {other:?}"),
    }
}

/// [§6.7] `stop_subagent` 冻结子 turn 的 trailing 流式段（review MED-3 回归）：
/// 子 bubble 的 `started_at` 清除、`duration_ms` 冻结——子 turn 不经过快照折叠
/// pass，不冻结则 trailing bubble 保持 Running 形态（elapsed 持续增长），详情
/// 面板对已完成 subagent 渲染永久的 `◐ Thinking… Ns`。
#[test]
#[serial]
fn test_subagent_stopped_freezes_child_trailing_bubble() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "agent-1".into(),
            agent_name: "researcher".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
            text: "child text".into(),
            message_id: Some("c1".into()),
            agent_id: Some("agent-1".into()),
        }),
    );

    // 流式期间：子 turn trailing bubble 持有 started_at（Running 形态）。
    let running_vms = state.current_turn.view_models().clone();
    let b = match &running_vms[0] {
        TuiRenderUnit::TuiSubAgentGroup(g) => match &g.view_models[0] {
            TuiRenderUnit::TuiAssistantBubble(b) => b,
            other => panic!("expected child TuiAssistantBubble, got {other:?}"),
        },
        other => panic!("expected TuiSubAgentGroup, got {other:?}"),
    };
    assert!(
        b.started_at.is_some(),
        "子 turn 流式段应持有 started_at（Running 形态）"
    );
    assert_eq!(b.duration_ms, None, "流式期间无冻结值");
    assert!(b.reasoning.is_none());

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "agent-1".into(),
            result: String::new(),
            is_error: false,
        },
    );

    // stop 后：started_at 清除 + duration_ms 冻结（详情面板不再显示增长中的
    // `◐ Thinking… Ns`）。
    let stopped_vms = state.current_turn.view_models().clone();
    let b = match &stopped_vms[0] {
        TuiRenderUnit::TuiSubAgentGroup(g) => match &g.view_models[0] {
            TuiRenderUnit::TuiAssistantBubble(b) => b,
            other => panic!("expected child TuiAssistantBubble, got {other:?}"),
        },
        other => panic!("expected TuiSubAgentGroup, got {other:?}"),
    };
    assert_eq!(
        b.started_at, None,
        "stop_subagent 后子 trailing 段 started_at 清除"
    );
    assert!(
        b.duration_ms.is_some(),
        "stop_subagent 后子 trailing 段 duration_ms 冻结"
    );
    assert!(b.reasoning.is_none());
}

#[test]
#[serial]
fn test_flush_retains_unpaired_completed_subagent_until_running_group_finishes() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);
    for (agent_id, text) in [("completed", "done"), ("running", "still running")] {
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::SubagentStarted {
                agent_id: agent_id.into(),
                agent_name: agent_id.into(),
                is_background: false,
                parent_tool_call_id: None,
            },
        );
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
                text: text.into(),
                message_id: Some(agent_id.into()),
                agent_id: Some(agent_id.into()),
            }),
        );
        if agent_id == "completed" {
            super::dispatch_and_notify(
                &mut state,
                &AcpEventData::SubagentStopped {
                    agent_id: agent_id.into(),
                    result: String::new(),
                    is_error: false,
                },
            );
        }
    }
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(state.current_turn.has_running_subagent());
    assert_eq!(
        state.current_turn.subagents.len(),
        2,
        "未配对的已完成子 Agent 不能越过仍在运行的分组单独归档（R05）"
    );
    assert!(
        !state.committed.iter().any(|unit| {
            matches!(unit, TuiRenderUnit::TuiSubAgentGroup(group) if group.agent_id == "completed")
        }),
        "committed 渲染在 current_turn 之前，提前归档会打乱分组顺序"
    );
    let archived_len = state.committed.len();
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert_eq!(state.committed.len(), archived_len, "重复 flush 不重复归档");
    // 移除 index 0 后，剩余容器与待配对表都必须指向新的 index 0。
    state
        .current_turn
        .start_tool(crate::kit::acp_types::ToolCardAccumulator::new(
            "late-launcher".into(),
            "Agent".into(),
            String::new(),
        ));
    assert!(
        state
            .current_turn
            .append_subagent_text("running", " continued")
    );
    let units = state.current_turn.view_models();
    let group = units
        .iter()
        .find_map(|unit| match unit {
            TuiRenderUnit::TuiSubAgentGroup(group) if group.agent_id == "running" => Some(group),
            _ => None,
        })
        .expect("运行中的分组必须仍在容器里");
    assert_eq!(group.agent_id, "running");
    assert!(group.view_models.iter().any(|unit| {
        matches!(unit, TuiRenderUnit::TuiAssistantBubble(b) if b.text.ends_with(" continued"))
    }));
    state.current_turn.stop_subagent("running", false, "");
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(state.current_turn.is_empty());
    assert_eq!(
        state
            .committed
            .iter()
            .filter(|unit| { matches!(unit, TuiRenderUnit::TuiSubAgentGroup(_)) })
            .count(),
        2
    );
}

#[test]
#[serial]
fn test_flush_resets_after_completed_subagent_is_archived() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);
    state
        .current_turn
        .append_text("before child", Some("root-before"));
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "done-agent".into(),
            agent_name: "done-agent".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "done-agent".into(),
            result: String::new(),
            is_error: false,
        },
    );
    state
        .current_turn
        .append_text("after child", Some("root-after"));
    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(state.current_turn.is_empty());
    assert_eq!(state.committed.len(), 3);
    assert!(
        matches!(&state.committed[0], TuiRenderUnit::TuiAssistantBubble(b) if b.text == "before child")
    );
    assert!(
        matches!(&state.committed[1], TuiRenderUnit::TuiSubAgentGroup(group) if group.agent_id == "done-agent")
    );
    assert!(
        matches!(&state.committed[2], TuiRenderUnit::TuiAssistantBubble(b) if b.text == "after child")
    );
}

/// 同步 sub-agent 的 ToolStarted/ToolEnded 事件应路由到 SubAgentAccumulator，
/// 并反映在当前 turn 的 TuiSubAgentGroup 中。
#[test]
#[serial]
fn test_dispatch_sync_subagent_tool_routed_to_group() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    // 启动同步 sub-agent
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "sync-1".into(),
            agent_name: "coder".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    // 工具开始
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
            agent_id: Some("sync-1".into()),
            tool_name: "Read".into(),
            tool_id: "tc-1".into(),
            input_summary: "path: foo.rs".into(),
            raw_input: serde_json::Value::Null,
            origin_message_id: None,
            origin_readable: None,
        }),
    );
    // 工具结束
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ToolEnded(crate::kit::stream_data::TuiToolEnded {
            images: Vec::new(),
            images_omitted: 0,
            agent_id: Some("sync-1".into()),
            tool_id: "tc-1".into(),
            output_summary: "10 lines".into(),
            is_error: false,
        }),
    );

    let current_turn = state.current_turn.view_models().clone();
    // current_turn 中应有 1 个 TuiSubAgentGroup
    assert_eq!(current_turn.len(), 1, "current_turn 应包含 1 个元素");
    match &current_turn[0] {
        TuiRenderUnit::TuiSubAgentGroup(group) => {
            assert_eq!(group.agent_id, "sync-1");
            assert!(
                !group.view_models.is_empty(),
                "group.view_models 应至少包含 1 个工具卡片，实际 {} 个",
                group.view_models.len()
            );
            let has_tool_card = group
                .view_models
                .iter()
                .any(|vm| matches!(vm, TuiRenderUnit::TuiToolCard(_)));
            assert!(
                has_tool_card,
                "group.view_models 应包含至少一个 TuiToolCard"
            );
        }
        other => panic!("expected TuiSubAgentGroup, got {other:?}"),
    }
}

/// Payloads stay in the session upload cache. Only the addressed, running child tool
/// receives bounded identities, even when a sibling uses the same tool ID.
#[test]
#[serial]
fn child_tool_images_are_bounded_scoped_and_clear_with_the_session() {
    use crate::kit::image_view::{self, Budget, ImageSource, UploadId};
    use crate::kit::stream_data::{TuiToolEnded, TuiToolImage, TuiToolStarted};
    use base64::Engine as _;
    use std::{io::Cursor, time::Duration};

    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    image_view::release_all_uploads();
    let mut state = make_state(SessionPhase::Idle, 0);
    for id in ["sync-img", "sibling"] {
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::SubagentStarted {
                agent_id: id.into(),
                agent_name: "coder".into(),
                is_background: false,
                parent_tool_call_id: None,
            },
        );
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::ToolStarted(TuiToolStarted {
                agent_id: Some(id.into()),
                tool_name: "Read".into(),
                tool_id: "same-tool-id".into(),
                input_summary: "screenshot".into(),
                raw_input: serde_json::Value::Null,
                origin_message_id: None,
                origin_readable: None,
            }),
        );
    }
    let images: Vec<_> = (0..crate::kit::inline_image::TOOL_IMAGE_MAX + 2)
        .map(|i| {
            let pixels =
                image::RgbaImage::from_pixel(16, 16, image::Rgba([i as u8, 120, 220, 255]));
            let mut bytes = Cursor::new(Vec::new());
            pixels
                .write_to(&mut bytes, image::ImageFormat::Png)
                .unwrap();
            TuiToolImage {
                mime_type: "image/png".into(),
                base64: base64::engine::general_purpose::STANDARD.encode(bytes.into_inner()),
            }
        })
        .collect();
    let ids: Vec<_> = images
        .iter()
        .map(|i| UploadId::from_payload(&i.base64, &i.mime_type))
        .collect();
    let event = TuiToolEnded {
        agent_id: Some("sync-img".into()),
        tool_id: "same-tool-id".into(),
        output_summary: "Child screenshot".into(),
        images,
        images_omitted: 1,
        is_error: false,
    };
    super::dispatch_and_notify(&mut state, &AcpEventData::ToolEnded(event.clone()));
    let unclaimed = event.images.last().unwrap().clone();
    let duplicate = TuiToolEnded {
        images: vec![unclaimed],
        ..event
    };
    super::dispatch_and_notify(&mut state, &AcpEventData::ToolEnded(duplicate));

    for vm in state.current_turn.view_models().iter() {
        let TuiRenderUnit::TuiSubAgentGroup(group) = vm else {
            panic!("expected a child");
        };
        let card = group
            .view_models
            .iter()
            .find_map(|vm| match vm {
                TuiRenderUnit::TuiToolCard(card) => Some(card),
                _ => None,
            })
            .unwrap();
        if group.agent_id == "sync-img" {
            assert_eq!(card.images, ids[..crate::kit::inline_image::TOOL_IMAGE_MAX]);
            assert_eq!(card.images_omitted, 3);
        } else {
            assert!(card.is_running && card.images.is_empty());
        }
    }
    assert!(image_view::request_until_ready(
        ImageSource::Uploaded(ids[0]),
        Budget::new(40, 12),
        Duration::from_secs(5)
    ));
    for (i, id) in ids.iter().enumerate() {
        assert_eq!(
            image_view::upload_available(*id),
            i < crate::kit::inline_image::TOOL_IMAGE_MAX
        );
    }
    image_view::release_all_uploads();
    assert!(ids.iter().all(|id| !image_view::upload_available(*id)));
}

/// M4 对照：顶层工具结束仍登记图片载荷，且只保留渲染上限
/// [`crate::kit::inline_image::TOOL_IMAGE_MAX`] 张（其余不会被请求/绘制）。
#[test]
#[serial]
fn test_root_tool_end_retains_images_up_to_render_limit() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    crate::kit::image_view::release_all_uploads();
    let mut state = make_state(SessionPhase::Idle, 0);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
            agent_id: None,
            tool_name: "Read".into(),
            tool_id: "tc-root-img".into(),
            input_summary: "shots".into(),
            raw_input: serde_json::Value::Null,
            origin_message_id: None,
            origin_readable: None,
        }),
    );
    let images: Vec<_> = (0..6)
        .map(|index| crate::kit::stream_data::TuiToolImage {
            mime_type: "image/png".into(),
            base64: format!("AQID{index}"),
        })
        .collect();
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::ToolEnded(crate::kit::stream_data::TuiToolEnded {
            images,
            images_omitted: 0,
            agent_id: None,
            tool_id: "tc-root-img".into(),
            output_summary: "Image read".into(),
            is_error: false,
        }),
    );

    let current_turn = state.current_turn.view_models().clone();
    let card = current_turn
        .iter()
        .find_map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card) => Some(card),
            _ => None,
        })
        .expect("顶层工具卡");
    assert_eq!(
        card.images.len(),
        crate::kit::inline_image::TOOL_IMAGE_MAX,
        "只 retain 渲染上限内的图片"
    );
    crate::kit::image_view::release_all_uploads();
}

/// [回归测试] 并行多 Agent 批次（multitask）里，非首个工具调用的 `ToolStarted`
/// 只在 dispatch 阶段发出（经 forwarder hop），会与子 Agent invoke 内直发的
/// `SubagentStarted` 竞争而晚到 TUI。晚到的 Agent 卡片必须接管早到的子分组：
/// 否则第二个 subagent 的工具行会挂在上一个仍在 loading 的 Agent 调用之下。
#[test]
#[serial]
fn test_late_agent_tool_card_adopts_early_subagent_group() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    let agent_tool = |tool_id: &str, summary: &str| {
        AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
            agent_id: None,
            tool_name: "Agent".into(),
            tool_id: tool_id.into(),
            input_summary: summary.into(),
            raw_input: serde_json::json!({ "prompt": summary }),
            origin_message_id: None,
            origin_readable: None,
        })
    };
    let child_tool = |agent_id: &str, tool_id: &str, name: &str| {
        AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
            agent_id: Some(agent_id.into()),
            tool_name: name.into(),
            tool_id: tool_id.into(),
            input_summary: format!("{name} input"),
            raw_input: serde_json::Value::Null,
            origin_message_id: None,
            origin_readable: None,
        })
    };

    // 第一个 Agent 调用：卡片先到（流式提前 ToolStarted），子分组紧随其后。
    super::dispatch_and_notify(&mut state, &agent_tool("agent-call-1", "start coder"));
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "child-1".into(),
            agent_name: "coder".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(&mut state, &child_tool("child-1", "child-tool-1", "Read"));

    // 第二个 Agent 调用的子 Agent 先启动（SubagentStarted 抢在父卡片之前到达）。
    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "child-2".into(),
            agent_name: "reviewer".into(),
            is_background: false,
            parent_tool_call_id: None,
        },
    );
    super::dispatch_and_notify(&mut state, &child_tool("child-2", "child-tool-2", "Grep"));
    // 迟到的第二个 Agent 卡片
    super::dispatch_and_notify(&mut state, &agent_tool("agent-call-2", "start reviewer"));

    let vms: Vec<_> = state.current_turn.view_models().iter().cloned().collect();
    let layout: Vec<String> = vms
        .iter()
        .map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card) => format!("card:{}", card.tool_id),
            TuiRenderUnit::TuiSubAgentGroup(group) => format!("group:{}", group.agent_id),
            other => format!("other:{other:?}"),
        })
        .collect();
    assert_eq!(
        layout,
        vec![
            "card:agent-call-1",
            "group:child-1",
            "card:agent-call-2",
            "group:child-2",
        ],
        "每个 Agent 调用必须紧跟自己的子分组，不得挂到上一个 loading 的 Agent 调用之下"
    );

    // 已发布快照同样保持该顺序（用户可见的消息区投影）：父工具卡被正文空档
    // 分组收进组行，组内首成员仍是该父卡片。
    let published = VIEW_MODELS.state().read().clone();
    let published_layout: Vec<String> = published
        .items
        .iter()
        .map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card) => format!("card:{}", card.tool_id),
            TuiRenderUnit::TuiCollapsedGroup(group) => match group.view_models.first() {
                Some(TuiRenderUnit::TuiToolCard(card)) => format!("card:{}", card.tool_id),
                other => format!("group:unexpected:{other:?}"),
            },
            TuiRenderUnit::TuiSubAgentGroup(group) => format!("group:{}", group.agent_id),
            other => format!("other:{other:?}"),
        })
        .collect();
    assert_eq!(published_layout, layout, "发布快照应保持增量投影的段顺序");
}

/// [回归测试] 并发批次下的身份配对：`SubagentStarted.parent_tool_call_id` 是
/// 配对权威依据。子 Agent 启动顺序与工具卡片顺序相反时，两个分组不得互换
/// （到达顺序兜底无法判定并发批次的真实归属）。
#[test]
#[serial]
fn test_concurrent_agent_calls_pair_by_parent_tool_call_id() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::Idle, 0);

    // 并行批次：两张 Agent 卡片都先到（ToolStarted 阶段）。
    for (tool_id, summary) in [
        ("agent-call-1", "start coder"),
        ("agent-call-2", "start reviewer"),
    ] {
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
                agent_id: None,
                tool_name: "Agent".into(),
                tool_id: tool_id.into(),
                input_summary: summary.into(),
                raw_input: serde_json::json!({ "prompt": summary }),
                origin_message_id: None,
                origin_readable: None,
            }),
        );
    }

    // 子 Agent 启动顺序与卡片顺序相反：第二个调用先启动。
    for (agent_id, agent_name, parent) in [
        ("child-2", "reviewer", "agent-call-2"),
        ("child-1", "coder", "agent-call-1"),
    ] {
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::SubagentStarted {
                agent_id: agent_id.into(),
                agent_name: agent_name.into(),
                is_background: false,
                parent_tool_call_id: Some(parent.into()),
            },
        );
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
                agent_id: Some(agent_id.into()),
                tool_name: "Read".into(),
                tool_id: format!("{agent_id}-tool"),
                input_summary: "file.rs".into(),
                raw_input: serde_json::Value::Null,
                origin_message_id: None,
                origin_readable: None,
            }),
        );
    }

    let layout: Vec<String> = state
        .current_turn
        .view_models()
        .iter()
        .map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card) => format!("card:{}", card.tool_id),
            TuiRenderUnit::TuiSubAgentGroup(group) => format!("group:{}", group.agent_id),
            other => format!("other:{other:?}"),
        })
        .collect();
    assert_eq!(
        layout,
        vec![
            "card:agent-call-1",
            "group:child-1",
            "card:agent-call-2",
            "group:child-2",
        ],
        "身份配对：并发批次里子分组必须落在自己的 Agent 调用之下，不得按到达顺序互换"
    );
}

#[test]
fn completed_subagent_is_consumed_only_at_archive_boundary() {
    let mut turn = crate::kit::acp_types::CurrentTurn::new();
    turn.start_subagent("done".into(), "done".into(), None);
    turn.start_subagent("running".into(), "running".into(), None);
    assert!(turn.subagents.iter().all(|subagent| !subagent.archived));
    turn.stop_subagent("done", false, "");
    assert_eq!(turn.subagents.len(), 2, "stop 本身保留路由窗口");
    let completed = turn.take_completed_subagents();
    assert_eq!(completed.len(), 1);
    assert_eq!(completed[0].agent_id, "done");
    assert!(completed[0].archived);
    assert!(!completed[0].is_running);
    assert_eq!(turn.subagents.len(), 1);
    assert!(turn.has_running_subagent());
    assert!(turn.take_completed_subagents().is_empty());
}

/// [回归测试 R05/M2] 后台 A 分组仍在运行时，已完成 B 分组随整轮一起归档，
/// 展示顺序不变；不能只抽 B 或把整轮留在 current_turn。
///
/// committed 整段渲染在 current_turn 之前；归档时必须保持 segment 顺序，
/// 否则用户看到的时间线会变成 `A 调用卡 → B 分组 → A 分组 → B 调用卡`。
#[test]
#[serial]
fn test_flush_does_not_reorder_completed_subagent_after_running_group() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    let mut state = make_state(SessionPhase::PromptRunning, 0);

    // A：后台子 Agent，启动卡已完成，分组仍运行。
    // B：同步子 Agent，卡片与分组都已完成，但其分组位于 A 分组之后。
    for (tool_id, agent_id, stop) in [
        ("agent-call-a", "agent-a", false),
        ("agent-call-b", "agent-b", true),
    ] {
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::ToolStarted(crate::kit::stream_data::TuiToolStarted {
                agent_id: None,
                tool_name: "Agent".into(),
                tool_id: tool_id.into(),
                input_summary: format!("start {agent_id}"),
                raw_input: serde_json::json!({ "prompt": agent_id }),
                origin_message_id: None,
                origin_readable: None,
            }),
        );
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::ToolEnded(crate::kit::stream_data::TuiToolEnded {
                images: Vec::new(),
                images_omitted: 0,
                agent_id: None,
                tool_id: tool_id.into(),
                output_summary: "started".into(),
                is_error: false,
            }),
        );
        super::dispatch_and_notify(
            &mut state,
            &AcpEventData::SubagentStarted {
                agent_id: agent_id.into(),
                agent_name: agent_id.into(),
                is_background: agent_id == "agent-a",
                parent_tool_call_id: Some(tool_id.into()),
            },
        );
        if stop {
            super::dispatch_and_notify(
                &mut state,
                &AcpEventData::TextChunk(crate::kit::stream_data::TuiTextChunk {
                    text: "done".into(),
                    message_id: Some(format!("{agent_id}-msg")),
                    agent_id: Some(agent_id.into()),
                }),
            );
            super::dispatch_and_notify(
                &mut state,
                &AcpEventData::SubagentStopped {
                    agent_id: agent_id.into(),
                    result: String::new(),
                    is_error: false,
                },
            );
        }
    }

    super::dispatch_and_notify(&mut state, &AcpEventData::TurnDone);
    assert!(
        state.current_turn.is_empty(),
        "只有后台 A 仍在运行，普通 TurnDone 必须整段归档并 reset（M2）"
    );

    let layout: Vec<String> = state
        .committed
        .iter()
        .map(|vm| match vm {
            TuiRenderUnit::TuiToolCard(card) => format!("card:{}", card.tool_id),
            TuiRenderUnit::TuiSubAgentGroup(group) => format!("group:{}", group.agent_id),
            other => format!("other:{other:?}"),
        })
        .collect();
    assert_eq!(
        layout,
        vec![
            "card:agent-call-a",
            "group:agent-a",
            "card:agent-call-b",
            "group:agent-b",
        ],
        "整段归档后展示顺序不变：B 分组仍必须位于运行中的 A 分组之后"
    );
}

/// Board contractor 作为父会话后台子运行：隐藏子会话的 Started/Stopped 必须产生
/// 主会话任务面板可见的 TuiSubAgentGroup，并保持 Board label 作为展示名。
#[test]
#[serial]
fn test_board_contractor_events_create_visible_subagent_group() {
    crate::kit::atoms::init_atoms();
    *VIEW_MODELS.state().write() = ViewModelsSnapshot::default();
    crate::kit::atoms::BG_AGENT_IDS.state().write().clear();
    let mut state = make_state(SessionPhase::PromptRunning, 0);

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStarted {
            agent_id: "board-child-7".into(),
            agent_name: "Board #7 · inspector".into(),
            is_background: true,
            parent_tool_call_id: None,
        },
    );
    let running = VIEW_MODELS.state().read().clone();
    let group = running
        .items
        .iter()
        .find_map(|unit| match unit {
            TuiRenderUnit::TuiSubAgentGroup(group) if group.agent_id == "board-child-7" => {
                Some(group)
            }
            _ => None,
        })
        .expect("Board contractor 必须作为可见 TuiSubAgentGroup 出现在主会话视图");
    assert_eq!(group.agent_name, "Board #7 · inspector");
    assert!(group.is_running, "Started 后分组处于运行态");

    super::dispatch_and_notify(
        &mut state,
        &AcpEventData::SubagentStopped {
            agent_id: "board-child-7".into(),
            result: "inspected".into(),
            is_error: false,
        },
    );
    let stopped = VIEW_MODELS.state().read().clone();
    let group = stopped
        .items
        .iter()
        .find_map(|unit| match unit {
            TuiRenderUnit::TuiSubAgentGroup(group) if group.agent_id == "board-child-7" => {
                Some(group)
            }
            _ => None,
        })
        .expect("Stopped 后分组仍可见（终态）");
    assert_eq!(group.agent_name, "Board #7 · inspector");
    assert!(!group.is_running, "Stopped 后分组必须结束运行态");
    assert!(!group.is_error);
}

#[path = "subagent_routing_test/background_routing.rs"]
mod background_routing;

use crate::kit::atoms::{VIEW_MODELS, ViewModelsSnapshot};

use super::dispatch_and_notify;
