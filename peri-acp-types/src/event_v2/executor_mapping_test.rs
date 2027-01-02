//! 协议映射与显式过滤契约。

use crate::event_v2::ObserveEvent;
use crate::event_v2::RenderEvent;
use crate::event_v2::StateEvent;

use crate::event::CompactTrigger;
use crate::event::ExecutorEvent;
use crate::identity::AgentId;
use crate::identity::AttemptId;

fn ids() -> (AttemptId, AgentId) {
    (AttemptId::new(), AgentId::new())
}

#[test]
fn test_user_input_delivered_maps_identity_generation_and_full_content() {
    let (attempt_id, agent_id) = ids();
    let input_id = uuid::Uuid::now_v7().to_string();
    let event = RenderEvent::UserInputDelivered {
        attempt_id: attempt_id.clone(),
        agent_id,
        generation: "generation".into(),
        input_id: input_id.clone(),
        content: crate::messages::MessageContent::text("完整\n用户输入"),
    };
    assert_eq!(event.attempt_id(), &attempt_id, "事件身份来自发射源");
    assert_eq!(event.agent_id(), agent_id, "Agent 身份必须保留");
    let encoded = serde_json::to_value(&event).unwrap();
    let decoded: RenderEvent = serde_json::from_value(encoded).unwrap();
    let ExecutorEvent::UserInputDelivered {
        generation,
        input_id: mapped_id,
        content,
    } = crate::event_v2::executor_mapping::render_event_to_executor(decoded).unwrap()
    else {
        panic!("应映射真实用户输入投递事件");
    };
    assert_eq!(mapped_id, input_id, "稳定输入身份不可重新生成");
    assert_eq!(generation, "generation", "会话代际必须保留");
    assert_eq!(content.text_content(), "完整\n用户输入", "多行输入必须保真");
}

#[test]
fn test_user_input_queue_snapshot_maps_without_losing_revision() {
    let (attempt_id, agent_id) = ids();
    let event = StateEvent::UserInputQueueChanged {
        attempt_id: attempt_id.clone(),
        agent_id,
        snapshot: crate::session::UserInputQueueSnapshot {
            session_id: "session".into(),
            generation: "generation".into(),
            revision: 42,
            active_request_id: None,
            items: vec![],
            terminal_items: vec![],
        },
    };
    assert_eq!(event.attempt_id(), &attempt_id, "会话控制事件也有稳定身份");
    assert_eq!(event.agent_id(), agent_id, "不允许 mapper 补造来源");
    let encoded = serde_json::to_value(&event).unwrap();
    let decoded: StateEvent = serde_json::from_value(encoded).unwrap();
    let ExecutorEvent::UserInputQueueChanged(snapshot) =
        crate::event_v2::executor_mapping::state_event_to_executor(decoded).unwrap()
    else {
        panic!("应映射队列快照");
    };
    assert_eq!(snapshot.revision, 42, "快照版本不可丢失");
    assert_eq!(snapshot.generation, "generation", "快照代际不可丢失");
}

#[test]
fn test_user_input_run_started_maps_prompt_identity() {
    let (attempt_id, agent_id) = ids();
    let event = StateEvent::UserInputRunStarted {
        attempt_id: attempt_id.clone(),
        agent_id,
        generation: "generation".into(),
        request_id: "ticket".into(),
    };
    let ExecutorEvent::UserInputRunStarted {
        generation,
        request_id,
    } = crate::event_v2::executor_mapping::state_event_to_executor(event).unwrap()
    else {
        panic!("应映射 mailbox 执行准入");
    };
    assert_eq!(
        (generation.as_str(), request_id.as_str()),
        ("generation", "ticket"),
        "HITL 生命周期必须绑定实际执行 ticket"
    );
}

#[test]
fn test_text_chunk_maps() {
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::TextChunk {
        attempt_id: attempt_id.clone(),
        agent_id,
        message_id: crate::messages::MessageId::new(),
        chunk: "hello".to_string(),
    };
    let executor_event =
        crate::event_v2::executor_mapping::render_event_to_executor(r).expect("TextChunk 应映射");
    match executor_event {
        ExecutorEvent::TextChunk {
            chunk,
            source_agent_id,
            ..
        } => {
            assert_eq!(chunk, "hello");
            assert_eq!(
                source_agent_id, None,
                "共享 mapper 不得把主 agent_id 解释为 SubAgent 来源"
            );
        }
        _ => panic!("应为 TextChunk"),
    }
}

#[test]
fn test_thinking_chunk_maps() {
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::ThinkingChunk {
        attempt_id: attempt_id.clone(),
        agent_id,
        message_id: crate::messages::MessageId::new(),
        chunk: "thinking".to_string(),
    };
    match crate::event_v2::executor_mapping::render_event_to_executor(r).unwrap() {
        ExecutorEvent::AiReasoning {
            text,
            message_id,
            source_agent_id,
        } => {
            assert_eq!(text, "thinking");
            // message_id 透传（ACP 标准 messageId 语义）
            assert!(
                !message_id.as_uuid().is_nil(),
                "message_id 必须透传非空 UUID"
            );
            // 共享 mapper 不推断运行角色；只有 SubAgent forwarder 会显式注入 child id。
            assert_eq!(source_agent_id, None);
        }
        _ => panic!("应为 AiReasoning"),
    }
}

#[test]
fn test_tool_started_maps() {
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::ToolStarted {
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: "tc_1".to_string(),
        name: "Read".to_string(),
        input: serde_json::json!("test input"),
        origin_message_id: None,
        origin_readable: None,
    };
    match crate::event_v2::executor_mapping::render_event_to_executor(r).unwrap() {
        ExecutorEvent::ToolStart {
            tool_call_id,
            name,
            input,
            ..
        } => {
            assert_eq!(tool_call_id, "tc_1");
            assert_eq!(name, "Read");
            assert_eq!(input, serde_json::json!("test input"));
        }
        _ => panic!("应为 ToolStart"),
    }
}

#[test]
fn test_tool_ended_maps() {
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::ToolEnded {
        images: Vec::new(),
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: "tc_1".to_string(),
        name: "Read".to_string(),
        output: "rejected".to_string(),
        is_error: true,
        subagent_failure: None,
    };
    match crate::event_v2::executor_mapping::render_event_to_executor(r).unwrap() {
        ExecutorEvent::ToolEnd {
            tool_call_id,
            is_error,
            ..
        } => {
            assert_eq!(tool_call_id, "tc_1");
            assert!(is_error);
        }
        _ => panic!("应为 ToolEnd"),
    }
}

#[test]
fn tool_end_moves_the_image_buffer() {
    let (attempt_id, agent_id) = ids();
    let data = "AAAA".repeat(65_536);
    let allocation = data.as_ptr();
    let event = RenderEvent::ToolEnded {
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: "read-image".into(),
        name: "Read".into(),
        output: "image".into(),
        is_error: false,
        images: vec![crate::tools::ToolImage {
            mime_type: "image/png".into(),
            data,
        }],
        subagent_failure: None,
    };
    let mapped = crate::event_v2::executor_mapping::render_event_to_executor(event);
    let Some(ExecutorEvent::ToolEnd { images, .. }) = mapped else {
        panic!("expected ToolEnd");
    };
    assert_eq!(images.len(), 1);
    assert_eq!(images[0].data.as_ptr(), allocation);
}

#[test]
fn test_render_event_tool_ended_carries_output() {
    // ToolEnded 携带非空 output → 共享协议映射 透传后 ExecutorEvent::ToolEnd.output 非空
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::ToolEnded {
        images: Vec::new(),
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: "tc_out".to_string(),
        name: "Bash".to_string(),
        output: "hello world\nline2".to_string(),
        is_error: false,
        subagent_failure: None,
    };
    match crate::event_v2::executor_mapping::render_event_to_executor(r)
        .expect("ToolEnded 应映射为 ToolEnd")
    {
        ExecutorEvent::ToolEnd {
            output,
            is_error,
            tool_call_id,
            name,
            ..
        } => {
            assert_eq!(tool_call_id, "tc_out");
            assert_eq!(name, "Bash");
            assert!(!is_error);
            assert_eq!(output, "hello world\nline2");
            assert!(!output.is_empty(), "output 透传后必须非空");
        }
        other => panic!("应为 ToolEnd，实际 {:?}", other),
    }
}

#[test]
fn test_budget_warning_maps() {
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::BudgetWarning {
        attempt_id: attempt_id.clone(),
        agent_id,
        used_tokens: 1000,
        total_tokens: 200000,
        percentage: 0.5,
    };
    match crate::event_v2::executor_mapping::render_event_to_executor(r).unwrap() {
        ExecutorEvent::ContextWarning {
            used_tokens,
            total_tokens,
            ..
        } => {
            assert_eq!(used_tokens, 1000);
            assert_eq!(total_tokens, 200000);
        }
        _ => panic!("应为 ContextWarning"),
    }
}

#[test]
fn test_hitl_pending_filtered() {
    let (attempt_id, agent_id) = ids();
    let r = RenderEvent::HitlPending {
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: "tc".to_string(),
        tool_name: "Bash".to_string(),
    };
    assert!(crate::event_v2::executor_mapping::render_event_to_executor(r).is_none());
}

#[test]
fn test_render_event_step_committed_carries_messages() {
    // StepCommitted（在 Render 层）携带 finalized_messages → StepCommitted.messages 全量透传
    let (attempt_id, agent_id) = ids();
    let msgs = vec![
        crate::messages::BaseMessage::human(crate::messages::MessageContent::text(
            "hello".to_string(),
        )),
        crate::messages::BaseMessage::ai(crate::messages::MessageContent::text(
            "world".to_string(),
        )),
    ];
    let r = RenderEvent::StepCommitted {
        attempt_id: attempt_id.clone(),
        agent_id,
        steps: 3,
        elapsed_secs: 0.1,
        finalized_messages: std::sync::Arc::new(msgs.clone()),
    };
    match crate::event_v2::executor_mapping::render_event_to_executor(r)
        .expect("StepCommitted 不应被丢弃")
    {
        ExecutorEvent::StepCommitted { messages, steps } => {
            assert_eq!(messages.len(), 2);
            assert_eq!(messages[0].content(), "hello");
            assert_eq!(messages[1].content(), "world");
            assert_eq!(steps, 3);
        }
        other => panic!("应为 StepCommitted，实际 {:?}", other),
    }
}

#[test]
fn test_state_event_snapshot_maps_to_meta() {
    // v2 StateSnapshot 应映射为 ExecutorEvent::StateSnapshotMeta，且字段完整透传
    let (attempt_id, agent_id) = ids();
    let s = StateEvent::StateSnapshot {
        attempt_id: attempt_id.clone(),
        agent_id,
        message_count: 9,
        total_tokens: 4321,
        current_step: 4,
        consecutive_failures: 2,
        budget_pct: Some(0.66),
        context_total_tokens: Some(150_000),
    };
    let exec_ev = crate::event_v2::executor_mapping::state_event_to_executor(s)
        .expect("StateSnapshot 不应被丢弃");
    match exec_ev {
        ExecutorEvent::StateSnapshotMeta {
            message_count,
            total_tokens,
            current_step,
            consecutive_failures,
            budget_pct,
            context_total_tokens,
        } => {
            assert_eq!(message_count, 9);
            assert_eq!(total_tokens, 4321);
            assert_eq!(current_step, 4);
            assert_eq!(consecutive_failures, 2);
            assert_eq!(budget_pct, Some(0.66));
            assert_eq!(context_total_tokens, Some(150_000));
        }
        other => panic!("应为 StateSnapshotMeta，实际 {:?}", other),
    }
}

#[test]
fn test_state_event_snapshot_meta_none_budget_preserved() {
    // budget_pct=None / context_total_tokens=None 应原样透传（无 context_budget 场景）
    let (attempt_id, agent_id) = ids();
    let s = StateEvent::StateSnapshot {
        attempt_id: attempt_id.clone(),
        agent_id,
        message_count: 0,
        total_tokens: 0,
        current_step: 0,
        consecutive_failures: 0,
        budget_pct: None,
        context_total_tokens: None,
    };
    match crate::event_v2::executor_mapping::state_event_to_executor(s).unwrap() {
        ExecutorEvent::StateSnapshotMeta {
            budget_pct,
            context_total_tokens,
            ..
        } => {
            assert!(budget_pct.is_none());
            assert!(context_total_tokens.is_none());
        }
        _ => panic!("应为 StateSnapshotMeta"),
    }
}

#[test]
fn test_observe_llm_call_end_maps_with_usage() {
    let (attempt_id, agent_id) = ids();
    let o = ObserveEvent::LlmCallEnd {
        attempt_id: attempt_id.clone(),
        agent_id,
        step: 7,
        model: "claude-sonnet-4".to_string(),
        output: "test output".to_string(),
        usage: Some(peri_model::TokenUsage {
            input_tokens: 500,
            output_tokens: 200,
            cache_creation_input_tokens: Some(30),
            cache_read_input_tokens: Some(400),
        }),
        request_id: Some("req-abc".to_string()),
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(o).unwrap() {
        ExecutorEvent::LlmCallEnd {
            usage,
            model,
            step,
            request_id,
            ..
        } => {
            let u = usage.expect("应有 usage");
            assert_eq!(u.input_tokens, 500);
            assert_eq!(u.output_tokens, 200);
            assert_eq!(
                u.cache_creation_input_tokens,
                Some(30),
                "cache_creation 必须从 v2 透传到 v1（v2 重做回归）"
            );
            assert_eq!(
                u.cache_read_input_tokens,
                Some(400),
                "cache_read 必须从 v2 透传到 v1（v2 重做回归）"
            );
            assert_eq!(model, "claude-sonnet-4");
            assert_eq!(step, 7, "step 字段应从 v2 透传到 v1（非 0）");
            assert_eq!(
                request_id.as_deref(),
                Some("req-abc"),
                "request_id 必须从 v2 透传到 v1，不得随 usage 迁移丢失"
            );
        }
        _ => panic!("应为 LlmCallEnd"),
    }
}

#[test]
fn test_observe_llm_call_end_none_usage_stays_none_but_keeps_request_id() {
    // provider 未返回 usage：v1 必须收到 None（不得构造 Some(0,0)）；
    // request_id 与 usage 独立，仍须透传；u32 上限外的数值也不再截断
    // （v1 类型本身就是 u32，超出范围的 provider 值在更上游就是 u32）。
    let (attempt_id, agent_id) = ids();
    let o = ObserveEvent::LlmCallEnd {
        attempt_id: attempt_id.clone(),
        agent_id,
        step: 4,
        model: "claude-sonnet-4".to_string(),
        output: "no usage".to_string(),
        usage: None,
        request_id: Some("req-no-usage".to_string()),
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(o)
        .expect("LlmCallEnd 应映射")
    {
        ExecutorEvent::LlmCallEnd {
            usage, request_id, ..
        } => {
            assert_eq!(usage, None, "缺失的 usage 不得被折叠为 0");
            assert_eq!(
                request_id.as_deref(),
                Some("req-no-usage"),
                "request_id 与 usage 独立，缺失 usage 也必须保留 id"
            );
        }
        other => panic!("应为 LlmCallEnd，实际 {other:?}"),
    }
}

#[test]
fn test_observe_llm_call_end_maps_with_output() {
    // v2 LlmCallEnd.output 非空 → 共享协议映射 透传到 ExecutorEvent::LlmCallEnd.output 非空
    let (attempt_id, agent_id) = ids();
    let o = ObserveEvent::LlmCallEnd {
        attempt_id: attempt_id.clone(),
        agent_id,
        step: 3,
        model: "claude-sonnet-4".to_string(),
        output: "final answer text".to_string(),
        usage: Some(peri_model::TokenUsage {
            input_tokens: 100,
            output_tokens: 50,
            cache_creation_input_tokens: None,
            cache_read_input_tokens: Some(0),
        }),
        request_id: None,
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(o)
        .expect("LlmCallEnd 应映射")
    {
        ExecutorEvent::LlmCallEnd {
            output,
            step,
            usage,
            ..
        } => {
            assert_eq!(output, "final answer text");
            assert_eq!(step, 3);
            assert_eq!(
                usage.and_then(|value| value.cache_read_input_tokens),
                Some(0),
                "显式零命中必须与 provider 未提供统计区分"
            );
        }
        _ => panic!("应为 LlmCallEnd"),
    }
}

#[test]
fn test_observe_llm_call_start_maps_with_messages_tools() {
    // v2 LlmCallStart 携带 messages + tools → 共享协议映射 不再返回 None
    let (attempt_id, agent_id) = ids();
    let s = ObserveEvent::LlmCallStart {
        attempt_id: attempt_id.clone(),
        agent_id,
        step: 2,
        messages: std::sync::Arc::new(vec![]),
        tools: vec![],
    };
    let mapped = crate::event_v2::executor_mapping::observe_event_to_executor(s)
        .expect("LlmCallStart 应映射为 Some");
    match mapped {
        ExecutorEvent::LlmCallStart {
            step,
            messages,
            tools,
        } => {
            assert_eq!(step, 2);
            assert!(messages.is_empty());
            assert!(tools.is_empty());
        }
        _ => panic!("应为 LlmCallStart"),
    }
}

#[test]
fn test_observe_compact_scheduled_maps_to_executor() {
    let (attempt_id, agent_id) = ids();
    let o = ObserveEvent::CompactScheduled {
        attempt_id,
        agent_id,
        step: 4,
        strategy: crate::event::CompactStrategy::Async,
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(o).unwrap() {
        ExecutorEvent::CompactScheduled {
            step,
            strategy,
            trigger,
            ..
        } => {
            assert_eq!(step, 4);
            assert_eq!(strategy, crate::event::CompactStrategy::Async);
            assert_eq!(trigger, CompactTrigger::Auto);
        }
        _ => panic!("应为 CompactScheduled"),
    }
}

#[test]
fn test_observe_compact_ended_maps_to_executor() {
    let (attempt_id, agent_id) = ids();
    let o = ObserveEvent::CompactEnded {
        attempt_id,
        agent_id,
        step: 4,
        strategy: crate::event::CompactStrategy::Async,
        outcome: crate::compact::CompactOutcome::Interrupted,
        deferral: None,
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(o).unwrap() {
        ExecutorEvent::CompactEnded { strategy, outcome } => {
            assert_eq!(strategy, crate::event::CompactStrategy::Async);
            assert_eq!(outcome, crate::compact::CompactOutcome::Interrupted);
        }
        _ => panic!("应为 CompactEnded"),
    }
}

#[test]
fn test_observe_messages_compacted_maps() {
    let (attempt_id, agent_id) = ids();
    let o = ObserveEvent::MessagesCompacted {
        attempt_id: attempt_id.clone(),
        agent_id,
        before_count: 100,
        after_count: 30,
        summary: "compressed".to_string(),
        messages: vec![],
        files: vec![],
        skills: vec![],
        re_inject_count: 0,
        strategy: crate::event::CompactStrategy::Micro,
        affected_count: 0,
        estimated_tokens_saved: 0,
        estimated_tokens_before: 0,
        estimated_tokens_after: 700,
        changed_messages: 0,
        changed_fields: 0,
        no_op_candidates: 0,
        full_escalation_reason: None,
        cache_hit_rate_before: 0.0,
        outcome: crate::compact::CompactOutcome::MicroApplied,
    };
    // Phase 5 Step 4：映射收敛为重建信号三字段（summary/messages/trigger）。
    match crate::event_v2::executor_mapping::observe_event_to_executor(o).unwrap() {
        ExecutorEvent::CompactCompleted {
            summary,
            trigger,
            estimated_tokens_after,
            ..
        } => {
            assert_eq!(summary, "compressed");
            assert_eq!(trigger, CompactTrigger::Auto);
            assert_eq!(estimated_tokens_after, 700);
        }
        _ => panic!("应为 CompactCompleted"),
    }
}

#[test]
fn test_observe_subagent_lifecycle_maps() {
    let (attempt_id, agent_id) = ids();
    let child = AgentId::new();

    let start = ObserveEvent::SubagentStart {
        attempt_id: attempt_id.clone(),
        agent_id,
        child_agent_id: child,
        agent_name: "researcher".to_string(),
        is_background: false,
        parent_tool_call_id: Some("tool-call-7".to_string()),
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(start).unwrap() {
        ExecutorEvent::SubagentStarted {
            agent_name,
            is_background,
            parent_tool_call_id,
            ..
        } => {
            assert_eq!(agent_name, "researcher");
            assert!(!is_background);
            // 父工具调用身份必须透传（TUI 配对依据），不能被映射层丢弃。
            assert_eq!(parent_tool_call_id.as_deref(), Some("tool-call-7"));
        }
        _ => panic!("应为 SubagentStarted"),
    }

    let stop = ObserveEvent::SubagentStop {
        attempt_id: AttemptId::new(),
        agent_id: AgentId::new(),
        child_agent_id: child,
        agent_name: "researcher".to_string(),
        result: "done".to_string(),
        is_error: false,
        subagent_failure: None,
    };
    match crate::event_v2::executor_mapping::observe_event_to_executor(stop).unwrap() {
        ExecutorEvent::SubagentStopped {
            agent_name, result, ..
        } => {
            assert_eq!(agent_name, "researcher");
            assert_eq!(result, "done");
        }
        _ => panic!("应为 SubagentStopped"),
    }
}

/// 工具事件必须把“真实所属 assistant 消息”与 v1 兼容的 turn 身份分开透传；
/// 三态可回读性原样透传；旧事件（无新字段）仍可解析为未知，且不回退成 turn 身份。
#[test]
fn test_tool_started_origin_message_identity_survives_mapping_and_legacy_payload() {
    let (attempt_id, agent_id) = ids();
    let origin = crate::messages::MessageId::new();
    let event = RenderEvent::ToolStarted {
        attempt_id: attempt_id.clone(),
        agent_id,
        tool_call_id: "tc-origin".to_string(),
        name: "Read".to_string(),
        input: serde_json::json!({}),
        origin_message_id: Some(origin),
        origin_readable: Some(true),
    };

    // 旧服务端/旧事件没有该字段：serde 默认 None，仍可解析。
    let mut legacy_value = serde_json::to_value(&event).unwrap();
    let legacy_fields = legacy_value
        .get_mut("ToolStarted")
        .and_then(serde_json::Value::as_object_mut)
        .expect("RenderEvent 按变体序列化");
    legacy_fields.remove("origin_message_id");
    legacy_fields.remove("origin_readable");
    let legacy_render: RenderEvent = serde_json::from_value(legacy_value).unwrap();
    assert!(matches!(
        legacy_render,
        RenderEvent::ToolStarted {
            origin_message_id: None,
            origin_readable: None,
            ..
        }
    ));

    let mapped = crate::event_v2::executor_mapping::render_event_to_executor(event).unwrap();
    let ExecutorEvent::ToolStart {
        message_id,
        origin_message_id,
        origin_readable,
        ..
    } = mapped
    else {
        panic!("应为 ToolStart");
    };
    assert_eq!(origin_message_id, Some(origin), "真实消息身份不得丢失");
    assert_eq!(
        origin_readable,
        Some(true),
        "可回读性必须原样透传，不得在映射层丢失"
    );
    assert_eq!(
        message_id.as_uuid(),
        uuid::Uuid::parse_str(attempt_id.as_str()).expect("AttemptId 为 UUID"),
        "v1 `message_id` 仍是 turn 派生值，语义不变"
    );

    // 嵌套执行：没有 origin，但显式声明不可回读。
    let nested =
        crate::event_v2::executor_mapping::render_event_to_executor(RenderEvent::ToolStarted {
            attempt_id: attempt_id.clone(),
            agent_id,
            tool_call_id: "tc-nested".to_string(),
            name: "Read".to_string(),
            input: serde_json::json!({}),
            origin_message_id: None,
            origin_readable: Some(false),
        })
        .unwrap();
    assert!(matches!(
        nested,
        ExecutorEvent::ToolStart {
            origin_message_id: None,
            origin_readable: Some(false),
            ..
        }
    ));

    // v1 wire 旧载荷（无 `origin_message_id` / `origin_readable`）解析为 None。
    let legacy_wire: ExecutorEvent = serde_json::from_value(serde_json::json!({
        "type": "tool_start",
        "value": {
            "message_id": uuid::Uuid::now_v7().to_string(),
            "tool_call_id": "tc-legacy",
            "name": "Read",
            "input": null,
            "source_agent_id": null
        }
    }))
    .unwrap();
    assert!(matches!(
        legacy_wire,
        ExecutorEvent::ToolStart {
            origin_message_id: None,
            origin_readable: None,
            ..
        }
    ));
}
