//! session_replay 行为测试：replay 的 Tool 消息必须与 live mapper 一致地
//! 写入标准 `content`（失败空文本用稳定 fallback），同时保留 rawOutput 与
//! replay meta。

use agent_client_protocol_schema::v2::{
    ContentBlock, SessionUpdate, ToolCallContent, ToolCallStatus, ToolCallUpdate,
    UpdateSessionNotification,
};
use agent_client_protocol_schema::MaybeUndefined;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::system_reminder::{
    ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
    ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
};
use peri_acp_types::PeriCaps;

use crate::dispatch::session_replay::EntryMarks;
use crate::dispatch::session_replay::LoadGeneration;
use crate::dispatch::session_replay::ReplayError;
use crate::dispatch::session_replay::ReplayMarks;
use crate::dispatch::session_replay::ReplaySender;
use peri_acp_types::messages::ContentBlock as PeriContentBlock;
use peri_acp_types::messages::MessageContent as PeriMessageContent;
use std::collections::HashMap;

/// 收集 replay 通知的测试 sender。
struct CollectSender {
    updates: std::sync::Mutex<Vec<SessionUpdate>>,
}

#[async_trait::async_trait]
impl ReplaySender for CollectSender {
    async fn send(&self, notif: UpdateSessionNotification) -> Result<(), ReplayError> {
        self.updates.lock().unwrap().push(notif.update);
        Ok(())
    }

    async fn send_system_reminder(
        &self,
        _session_id: &str,
        _reminder: &peri_acp_types::system_reminder::SystemReminder,
        _caps: &PeriCaps,
        _marks: &EntryMarks<'_>,
    ) -> Result<(), ReplayError> {
        // 本 fixture 只收集标准 SessionUpdate；结构化 reminder 由专用测试 sender 覆盖。
        Ok(())
    }
}

async fn collect_replay(history: Vec<BaseMessage>) -> Vec<SessionUpdate> {
    let sender = CollectSender {
        updates: std::sync::Mutex::new(Vec::new()),
    };
    let caps = PeriCaps {
        replay: true,
        ..PeriCaps::default()
    };
    // 位置表留空：这些用例只验证 `session/update` 出口的字段，存储序位置由历史分页
    // 用例覆盖（`host/history_page_wire_test.rs` 的合并契约断言）。
    let positions = HashMap::new();
    let generation = LoadGeneration::from_client("gen-1");
    let marks = ReplayMarks::new(&generation, "s1", &positions);
    crate::dispatch::session_replay::replay_session_history("s1", &history, &sender, &caps, &marks)
        .await
        .expect("replay 发送失败");
    sender.updates.into_inner().unwrap()
}

/// Responses native replay data stays in persistence; ACP only publishes the
/// readable projection and exactly one tool call when loading the same message.
#[tokio::test]
async fn responses_provider_state_is_hidden_but_tool_call_survives_history_replay() {
    use peri_acp_types::messages::ToolCallRequest;

    for embedded_tool in [false, true] {
        let mut blocks = vec![
            PeriContentBlock::Text {
                text: "visible answer".into(),
            },
            PeriContentBlock::Reasoning {
                text: "visible summary".into(),
                signature: None,
            },
            PeriContentBlock::ProviderState {
                provider: "openai_responses".into(),
                data: serde_json::json!({"version": 1, "items": [{"type": "reasoning", "encrypted_content": "private-ciphertext-fixture"}]}),
            },
        ];
        if embedded_tool {
            blocks.push(PeriContentBlock::ToolUse {
                id: "call_history".into(),
                name: "Read".into(),
                input: serde_json::json!({"path": "a.rs"}),
            });
        }
        let message = BaseMessage::ai_with_tool_calls(
            PeriMessageContent::Blocks(blocks),
            vec![ToolCallRequest::new(
                "call_history",
                "Read",
                serde_json::json!({"path": "a.rs"}),
            )],
        );
        let persisted = serde_json::to_vec(&message).unwrap();
        assert!(String::from_utf8_lossy(&persisted).contains("private-ciphertext-fixture"));
        let restored: BaseMessage = serde_json::from_slice(&persisted).unwrap();
        let updates = collect_replay(vec![restored]).await;
        assert_eq!(
            updates.len(),
            3,
            "text, summary and a single tool call only"
        );
        let wire = serde_json::to_string(&updates).unwrap();
        assert!(!wire.contains("private-ciphertext-fixture"));
        assert!(!wire.contains("provider_state"));
        assert!(wire.contains("visible answer") && wire.contains("visible summary"));
        let calls: Vec<_> = updates
            .iter()
            .filter_map(|update| match update {
                SessionUpdate::ToolCallUpdate(call) => Some(call),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls.len(),
            1,
            "tool_calls and embedded ToolUse must deduplicate"
        );
        assert_eq!(calls[0].tool_call_id.to_string(), "call_history");
        assert_eq!(
            calls[0].raw_input,
            MaybeUndefined::Value(serde_json::json!({"path": "a.rs"}))
        );
    }
}

/// REQ-H04：回放通知带本次 load 的代次（紧挨 `periReplay`），未协商的连接一个私有字段都不带。
#[tokio::test]
async fn replay_notifications_carry_the_load_generation_next_to_the_replay_marker() {
    let generation = LoadGeneration::from_client("gen-42");
    let positions = HashMap::new();
    let marks = ReplayMarks::new(&generation, "s1", &positions);
    let negotiated = PeriCaps {
        replay: true,
        ..PeriCaps::default()
    };
    let sender = CollectSender {
        updates: std::sync::Mutex::new(Vec::new()),
    };
    crate::dispatch::session_replay::replay_session_history(
        "s1",
        &[BaseMessage::human("hello")],
        &sender,
        &negotiated,
        &marks,
    )
    .await
    .unwrap();
    let updates = sender.updates.into_inner().unwrap();
    let meta = serde_json::to_value(&updates[0]).unwrap()["_meta"].clone();
    assert_eq!(meta["periReplay"], serde_json::Value::Bool(true));
    assert_eq!(meta["periLoadGeneration"], "gen-42");

    let sender = CollectSender {
        updates: std::sync::Mutex::new(Vec::new()),
    };
    // 未协商分页：回放不带条目身份 / 位置戳（`periReplay` 仍按 `caps.replay` 单独判定）。
    let no_pagination = ReplayMarks::without_entry_marks(&generation, "s1");
    crate::dispatch::session_replay::replay_session_history(
        "s1",
        &[BaseMessage::human("hello")],
        &sender,
        &negotiated,
        &no_pagination,
    )
    .await
    .unwrap();
    let updates = sender.updates.into_inner().unwrap();
    let meta = serde_json::to_value(&updates[0]).unwrap()["_meta"].clone();
    assert_eq!(meta["periReplay"], serde_json::Value::Bool(true));
    assert_eq!(meta["periLoadGeneration"], "gen-42");
    assert!(
        meta.get("periEntryId").is_none() && meta.get("periPosition").is_none(),
        "未协商分页的连接不得到条目身份 / 位置戳：{meta}"
    );

    let sender = CollectSender {
        updates: std::sync::Mutex::new(Vec::new()),
    };
    crate::dispatch::session_replay::replay_session_history(
        "s1",
        &[BaseMessage::human("hello")],
        &sender,
        &PeriCaps::default(),
        &no_pagination,
    )
    .await
    .unwrap();
    let updates = sender.updates.into_inner().unwrap();
    assert_eq!(
        serde_json::to_value(&updates[0]).unwrap()["_meta"],
        serde_json::Value::Null,
        "未协商回放标记的连接不引入 Peri 私有字段"
    );
}

/// REQ-H01-3 / 合并契约：协商过分页的连接在初始回放里拿到**与历史页可比**的条目身份与
/// 位置戳（`periEntryId` / `periPosition`），本线程没有行的条目只有身份、没有位置。
#[tokio::test]
async fn replay_marks_carry_the_same_entry_identity_and_position_as_a_history_page() {
    let generation = LoadGeneration::from_client("gen-merge");
    let visible = BaseMessage::human("hello");
    let inherited = BaseMessage::ai("from the frozen prefix");
    let mut positions = HashMap::new();
    positions.insert(visible.id(), 42_u64);
    let marks = ReplayMarks::new(&generation, "s1", &positions);
    let sender = CollectSender {
        updates: std::sync::Mutex::new(Vec::new()),
    };

    crate::dispatch::session_replay::replay_session_history(
        "s1",
        &[visible.clone(), inherited.clone()],
        &sender,
        &PeriCaps {
            replay: true,
            history_pagination: true,
            ..PeriCaps::default()
        },
        &marks,
    )
    .await
    .unwrap();
    let updates = sender.updates.into_inner().unwrap();
    let own = serde_json::to_value(&updates[0]).unwrap();
    let own_meta = own["_meta"].clone();
    assert_eq!(
        own_meta["periEntryId"],
        serde_json::json!(crate::dispatch::session_replay::entry_id(
            "s1",
            visible.id()
        )),
        "回放与历史页必须给出同一个身份字符串"
    );
    assert_eq!(
        own_meta["periPosition"],
        serde_json::json!(42),
        "位置戳就是历史页 `items[].position` 的那把尺子"
    );

    let inherited_update = serde_json::to_value(&updates[1]).unwrap();
    let inherited_meta = inherited_update["_meta"].clone();
    assert_eq!(
        inherited_meta["periEntryId"],
        serde_json::json!(crate::dispatch::session_replay::entry_id(
            "s1",
            inherited.id()
        )),
        "继承条目没有存储行，但仍然带身份"
    );
    assert!(
        inherited_meta.get("periPosition").is_none(),
        "继承条目在本线程没有行，不得编造位置：{inherited_meta}"
    );
}

#[tokio::test]
async fn persisted_reminder_is_not_replayed_as_user_content() {
    let reminder = TrustedSystemReminderFactory::for_producer()
        .construct(SystemReminder {
            version: SYSTEM_REMINDER_VERSION,
            category: ReminderCategory::Lifecycle,
            source: ReminderSource("replay_test".into()),
            kind: "complete".into(),
            severity: ReminderSeverity::Info,
            delivery: ReminderDelivery::Configurable,
            audiences: ReminderAudiences(vec![ReminderAudience::Tui]),
            body: "system only".into(),
            summary: None,
            metadata: serde_json::json!({}),
        })
        .unwrap();
    let history = vec![
        PersistedPayload::Message(BaseMessage::human("user")),
        PersistedPayload::SystemReminder {
            id: peri_acp_types::messages::MessageId::new(),
            reminder,
        },
        PersistedPayload::Message(BaseMessage::ai("answer")),
    ];
    let sender = CollectSender {
        updates: std::sync::Mutex::new(Vec::new()),
    };
    let positions = HashMap::new();
    let generation = LoadGeneration::from_client("gen-1");
    let marks = ReplayMarks::new(&generation, "s1", &positions);
    crate::dispatch::session_replay::replay_persisted_session_history(
        "s1",
        &history,
        &sender,
        &PeriCaps::default(),
        &marks,
    )
    .await
    .unwrap();
    let updates = sender.updates.into_inner().unwrap();
    assert_eq!(updates.len(), 2);
    assert!(matches!(updates[0], SessionUpdate::UserMessageChunk(_)));
    assert!(matches!(updates[1], SessionUpdate::AgentMessageChunk(_)));
}

/// 提取 `ToolCallUpdate.content` 中唯一 Text block 的文本。
fn tool_call_output_text(fields: &ToolCallUpdate) -> String {
    let content = fields
        .content
        .value()
        .expect("标准 output content 必须存在");
    assert_eq!(content.len(), 1, "标准 output 应为单个文本块");
    match &content[0] {
        ToolCallContent::Content(c) => match &c.content {
            ContentBlock::Text(t) => t.text.clone(),
            other => panic!("预期 Text ContentBlock，实际: {other:?}"),
        },
        other => panic!("预期 ToolCallContent::Content，实际: {other:?}"),
    }
}

#[tokio::test]
async fn test_replay_tool_failure_writes_standard_output_raw_and_meta() {
    // replay 失败工具 → status=failed + 标准 content 文本 + rawOutput +
    // replay meta 同时存在，与 live mapper 形态一致。
    let updates = collect_replay(vec![BaseMessage::tool_error("tc-1", "some error")]).await;
    assert_eq!(updates.len(), 1);
    match &updates[0] {
        SessionUpdate::ToolCallUpdate(update) => {
            assert_eq!(update.status, MaybeUndefined::Value(ToolCallStatus::Failed));
            assert_eq!(tool_call_output_text(update), "some error");
            assert_eq!(
                update.raw_output,
                MaybeUndefined::Value(serde_json::Value::String("some error".to_string()))
            );
            let meta = update.meta.value().expect("replay meta 必须存在");
            assert_eq!(meta.get("periReplay"), Some(&serde_json::Value::Bool(true)));
        }
        other => panic!("预期 ToolCallUpdate，实际: {other:?}"),
    }
}

#[tokio::test]
async fn test_replay_tool_failure_keeps_safe_subagent_diagnostic_meta() {
    let failure = peri_acp_types::error::SafeSubagentFailure::new(
        "child-1",
        peri_acp_types::error::SafeModelErrorDiagnostic::from_model(
            peri_model::ModelError::http_status(429, "provider.example", Some("req-1"))
                .diagnostic(),
        ),
    )
    .expect("valid safe failure");
    let message = BaseMessage::tool_result_with_execution_and_failure(
        "tc-safe",
        "child failed",
        true,
        None,
        Some(failure),
    );
    let updates = collect_replay(vec![message]).await;
    let SessionUpdate::ToolCallUpdate(update) = &updates[0] else {
        panic!("expected ToolCallUpdate");
    };
    let meta = update.meta.value().expect("replay meta must exist");
    assert_eq!(meta["periReplay"], serde_json::Value::Bool(true));
    assert_eq!(
        meta["peri"]["subagentFailure"]["child_thread_id"],
        "child-1"
    );
    assert_eq!(meta["peri"]["subagentFailure"]["diagnostic"]["status"], 429);
    assert!(!serde_json::to_string(meta)
        .unwrap()
        .contains("provider body"));
}

/// 回放契约：历史工具消息里的 image 块**不回放**（会话内可见、回放只投影文本），
/// 只保留 `[image: mime]` 文本占位。原因是事件体积/首屏成本，见
/// `session_replay::project_message_updates` 的工具结果分支。
#[tokio::test]
async fn test_replay_tool_message_never_emits_image_blocks() {
    let text = "Image read\n[image: image/png]";
    let message = BaseMessage::tool_result_with_execution_and_failure(
        "tc-replay-img",
        PeriMessageContent::Blocks(vec![
            PeriContentBlock::Text { text: text.into() },
            PeriContentBlock::Image {
                source: peri_acp_types::messages::ImageSource::Base64 {
                    media_type: "image/png".into(),
                    data: "AQID".into(),
                },
            },
        ]),
        false,
        None,
        None,
    );
    let updates = collect_replay(vec![message]).await;
    let SessionUpdate::ToolCallUpdate(update) = &updates[0] else {
        panic!("expected ToolCallUpdate");
    };
    let content = update.content.value().expect("content");
    assert!(
        content.iter().all(|block| !matches!(
            block,
            ToolCallContent::Content(content)
                if matches!(&content.content, ContentBlock::Image(_))
        )),
        "回放不得重新下发图片块：{content:?}"
    );
    assert_eq!(
        tool_call_output_text(update),
        text,
        "文本占位仍在，回放不丢语义"
    );
    assert_eq!(
        update.raw_output,
        MaybeUndefined::Value(serde_json::Value::String(text.to_string()))
    );
}

#[tokio::test]
async fn test_replay_tool_success_writes_standard_output() {
    // replay 成功工具 → status=completed + 标准 content 文本 + rawOutput
    let updates = collect_replay(vec![BaseMessage::tool_result("tc-2", "ok")]).await;
    match &updates[0] {
        SessionUpdate::ToolCallUpdate(update) => {
            assert_eq!(
                update.status,
                MaybeUndefined::Value(ToolCallStatus::Completed)
            );
            assert_eq!(tool_call_output_text(update), "ok");
            assert!(
                update.raw_output.is_value(),
                "raw_output 必须保留以维持机器消费兼容"
            );
        }
        other => panic!("预期 ToolCallUpdate，实际: {other:?}"),
    }
}

#[tokio::test]
async fn test_replay_typed_execution_message_keeps_bounded_text_and_failure_status() {
    let message = BaseMessage::tool_result_with_execution(
        "tc-evidence",
        "head\n[Execution status: failed, exit_code: 7, output_ref: /tmp/full-output.txt]",
        true,
        Some(peri_acp_types::tools::ToolExecutionEvidence {
            status: peri_acp_types::tools::ToolExecutionStatus::Failed,
            exit_code: Some(7),
            output_ref: Some("/tmp/full-output.txt".into()),
            output_truncated: true,
            task_id: None,
        }),
    );
    let updates = collect_replay(vec![message]).await;
    match &updates[0] {
        SessionUpdate::ToolCallUpdate(update) => {
            assert_eq!(update.status, MaybeUndefined::Value(ToolCallStatus::Failed));
            assert!(tool_call_output_text(update).contains("status: failed"));
            assert_eq!(
                update.raw_output,
                MaybeUndefined::Value(serde_json::Value::String(
                    "head\n[Execution status: failed, exit_code: 7, output_ref: /tmp/full-output.txt]"
                        .into()
                ))
            );
        }
        other => panic!("预期 ToolCallUpdate，实际: {other:?}"),
    }
}

#[tokio::test]
async fn test_replay_typed_execution_facts_project_summary_when_body_has_none() {
    let message = BaseMessage::tool_result_with_execution(
        "tc-facts",
        "raw body",
        true,
        Some(peri_acp_types::tools::ToolExecutionEvidence {
            status: peri_acp_types::tools::ToolExecutionStatus::RunningAfterTimeout,
            exit_code: None,
            output_ref: Some("/tmp/full-output.txt".into()),
            output_truncated: true,
            task_id: Some("shell-1".into()),
        }),
    );
    let updates = collect_replay(vec![message]).await;
    match &updates[0] {
        SessionUpdate::ToolCallUpdate(update) => {
            let output = tool_call_output_text(update);
            assert!(output.contains("status: running_after_timeout"));
            assert!(output.contains("task_id: shell-1"));
            assert_eq!(output.matches("status: running_after_timeout").count(), 1);
            assert_eq!(
                update.raw_output,
                MaybeUndefined::Value(serde_json::Value::String(output))
            );
        }
        other => panic!("预期 ToolCallUpdate，实际: {other:?}"),
    }
}

#[tokio::test]
async fn test_replay_tool_failure_empty_text_uses_fallback() {
    // replay 失败且文本为空 → 标准 content 使用与 live mapper 相同的
    // 稳定非空 fallback；rawOutput 保持空串表达。
    let updates = collect_replay(vec![BaseMessage::tool_error("tc-3", "")]).await;
    match &updates[0] {
        SessionUpdate::ToolCallUpdate(update) => {
            assert_eq!(update.status, MaybeUndefined::Value(ToolCallStatus::Failed));
            assert_eq!(
                tool_call_output_text(update),
                "Tool execution failed",
                "fallback 文案必须与 live mapper 一致且非空"
            );
            assert_eq!(
                update.raw_output,
                MaybeUndefined::Value(serde_json::Value::String(String::new()))
            );
        }
        other => panic!("预期 ToolCallUpdate，实际: {other:?}"),
    }
}

#[tokio::test]
async fn test_investigation_compact_file_must_not_be_user_bubble() {
    let updates = collect_replay(vec![BaseMessage::human(
        "[最近读取的文件: /src/example.rs]\nfn example() {}",
    )])
    .await;
    assert!(
        updates.is_empty(),
        "内部文件上下文被回放成用户消息: {updates:?}"
    );
}

/// [回归测试] 历史工具的三个入口过去省略 kind，导致恢复后 Bash/Read 变为 Other。
#[tokio::test]
async fn test_replay_tool_start_kind_matches_live_across_history_encodings() {
    use agent_client_protocol_schema::v2::ToolKind;
    use peri_acp_types::event::ExecutorEvent;
    use peri_acp_types::messages::{MessageId, ToolCallRequest};
    for (name, kind) in [
        ("Bash", ToolKind::Execute),
        ("Read", ToolKind::Read),
        ("mcp__server__tool", ToolKind::Other),
    ] {
        let input = serde_json::json!({"argument": "value"});
        let call = ToolCallRequest::new("tc-kind", name, input.clone());
        let messages = [
            BaseMessage::ai_with_tool_calls("", vec![call.clone()]),
            // ai_from_blocks 同时填入 tool_calls；仍只能发射一次。
            BaseMessage::ai_from_blocks(vec![PeriContentBlock::ToolUse {
                id: call.id.clone(),
                name: call.name.clone(),
                input: call.arguments.clone(),
            }]),
            BaseMessage::ai_with_tool_calls(PeriMessageContent::Blocks(vec![]), vec![call]),
        ];
        let live = crate::event::map_event(
            &ExecutorEvent::ToolStart {
                message_id: MessageId::new(),
                tool_call_id: "tc-kind".into(),
                name: name.into(),
                input: input.clone(),
                source_agent_id: None,
                origin_message_id: None,
                origin_readable: None,
            },
            200_000,
            &PeriCaps::default(),
        );
        let SessionUpdate::ToolCallUpdate(live_call) = &live[0].updates[0] else {
            panic!("预期 live ToolCallUpdate");
        };
        for message in messages {
            let updates = collect_replay(vec![message]).await;
            let calls: Vec<_> = updates
                .iter()
                .filter_map(|update| match update {
                    SessionUpdate::ToolCallUpdate(call) => Some(call),
                    _ => None,
                })
                .collect();
            assert_eq!(calls.len(), 1, "历史工具不能重复发射");
            assert_eq!(calls[0].kind.value(), Some(&kind));
            let mut replay = serde_json::to_value(calls[0]).unwrap();
            assert_eq!(replay["_meta"]["periReplay"], true);
            replay.as_object_mut().unwrap().remove("_meta");
            assert_eq!(replay, serde_json::to_value(live_call).unwrap());
        }
    }
}

#[tokio::test]
async fn test_replay_tool_completion_keeps_raw_output_compatibility_and_failure_meta() {
    use peri_acp_types::event::ExecutorEvent;
    use peri_acp_types::messages::MessageId;
    let failure = peri_acp_types::error::SafeSubagentFailure::new(
        "child-1",
        peri_acp_types::error::SafeModelErrorDiagnostic::from_model(
            peri_model::ModelError::http_status(429, "provider.example", Some("req-1"))
                .diagnostic(),
        ),
    )
    .unwrap();
    for output in ["  ", r#"{"error":"failed"}"#] {
        let live = crate::event::map_event(
            &ExecutorEvent::ToolEnd {
                images: Vec::new(),
                message_id: MessageId::new(),
                tool_call_id: "tc-completion".into(),
                name: "delegate".into(),
                output: output.into(),
                is_error: true,
                source_agent_id: Some("child-source".into()),
                subagent_failure: Some(failure.clone()),
            },
            200_000,
            &PeriCaps::default(),
        );
        assert_eq!(live[0].source_agent_id.as_deref(), Some("child-source"));
        let SessionUpdate::ToolCallUpdate(live_update) = &live[0].updates[0] else {
            panic!("预期 live ToolCallUpdate");
        };
        for replay_cap in [false, true] {
            let sender = CollectSender {
                updates: std::sync::Mutex::new(Vec::new()),
            };
            let positions = HashMap::new();
            let generation = LoadGeneration::from_client("gen-1");
            let marks = ReplayMarks::new(&generation, "s1", &positions);
            crate::dispatch::session_replay::replay_session_history(
                "s1",
                &[BaseMessage::tool_result_with_execution_and_failure(
                    "tc-completion",
                    output,
                    true,
                    None,
                    Some(failure.clone()),
                )],
                &sender,
                &PeriCaps {
                    replay: replay_cap,
                    ..PeriCaps::default()
                },
                &marks,
            )
            .await
            .unwrap();
            let updates = sender.updates.into_inner().unwrap();
            let SessionUpdate::ToolCallUpdate(replay_update) = &updates[0] else {
                panic!("预期 replay ToolCallUpdate");
            };
            assert_eq!(
                replay_update.status,
                MaybeUndefined::Value(ToolCallStatus::Failed)
            );
            let text = tool_call_output_text(replay_update);
            assert_eq!(text, tool_call_output_text(live_update));
            assert_eq!(
                text,
                if output.trim().is_empty() {
                    "Tool execution failed"
                } else {
                    output
                }
            );
            assert!(replay_update.title.is_undefined());
            assert_eq!(
                live_update.title.value().map(String::as_str),
                Some("delegate")
            );
            assert_eq!(
                replay_update.raw_output,
                MaybeUndefined::Value(serde_json::json!(output))
            );
            assert_eq!(
                live_update.raw_output,
                MaybeUndefined::Value(
                    serde_json::from_str(output).unwrap_or_else(|_| serde_json::json!(output))
                )
            );
            let meta = replay_update.meta.value().unwrap();
            assert_eq!(meta["peri"], live_update.meta.value().unwrap()["peri"]);
            assert_eq!(
                meta["peri"]["subagentFailure"]["child_thread_id"],
                "child-1"
            );
            assert_eq!(
                meta.get("periReplay"),
                replay_cap.then_some(&serde_json::Value::Bool(true))
            );
        }
    }
}
