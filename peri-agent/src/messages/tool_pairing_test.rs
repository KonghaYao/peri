use crate::agent::compact_v2::projection::ProviderCapabilities;
use crate::agent::model_bridge::AgentModelBridge;
use crate::messages::tool_pairing::MISSING_RESULT;
use crate::messages::BaseMessage;
use crate::messages::ContentBlock;
use crate::messages::MessageContent;
use crate::messages::ToolCallRequest;
use crate::session::transcript::MessageTranscript;
use serde_json::json;

fn assistant(ids: &[&str]) -> BaseMessage {
    BaseMessage::ai_with_tool_calls(
        "calling tools",
        ids.iter()
            .map(|id| ToolCallRequest::new(*id, "Read", json!({})))
            .collect(),
    )
}

fn replay_assistant() -> BaseMessage {
    BaseMessage::ai_from_blocks(vec![
        ContentBlock::tool_use("replay", "Read", json!({})),
        ContentBlock::ProviderState {
            provider: "openai_responses".into(),
            data: json!({"version":1,"items":[{"type":"reasoning","encrypted_content":"opaque"}]}),
        },
    ])
}

#[tokio::test]
async fn rewind_cannot_repair_partial_replay_unit_with_invented_result() {
    let mut transcript = MessageTranscript::new();
    let assistant_id = transcript.append(replay_assistant());
    transcript.append(BaseMessage::tool_result("replay", "actual evidence"));
    transcript.append(BaseMessage::human("continue"));
    assert!(
        crate::agent::compact_v2::projection::render_persisted_llm_view(
            &transcript,
            &ProviderCapabilities::openai()
        )
        .is_ok()
    );
    transcript
        .rewind_to(assistant_id)
        .await
        .expect("the rewind to fixture result is required for this assertion");
    let error = crate::agent::compact_v2::projection::render_persisted_llm_view(
        &transcript,
        &ProviderCapabilities::openai(),
    )
    .unwrap_err();
    assert!(error
        .to_string()
        .contains("incomplete provider replay unit"));
    assert_eq!(transcript.visible_messages().len(), 1);
    assert!(transcript.visible_messages()[0]
        .message_content()
        .has_provider_state());
}

#[test]
fn fork_keeps_complete_replay_unit_and_rejects_partial_ancestor() {
    let original = vec![
        replay_assistant(),
        BaseMessage::tool_result("replay", "actual evidence"),
    ];
    let saved =
        serde_json::to_vec(&original).expect("to_vec must accept this test fixture representation");
    let restored: Vec<BaseMessage> = serde_json::from_slice(&saved)
        .expect("from_slice must accept this test fixture representation");
    let complete = MessageTranscript::new().with_ancestor(restored.clone());
    let view = crate::agent::compact_v2::projection::render_persisted_llm_view(
        &complete,
        &ProviderCapabilities::openai(),
    )
    .expect("the render persisted llm view fixture result is required for this assertion");
    assert_eq!(serialized(&view), serialized(&original));
    let partial = MessageTranscript::new().with_ancestor(vec![restored[0].clone()]);
    assert!(
        crate::agent::compact_v2::projection::render_persisted_llm_view(
            &partial,
            &ProviderCapabilities::openai()
        )
        .is_err()
    );
}

fn serialized(messages: &[BaseMessage]) -> serde_json::Value {
    serde_json::to_value(messages).expect("to_value must accept this test fixture representation")
}

/// [回归测试] 隐藏 AgentResult 不应改变历史调用身份、结果或顺序。
#[test]
fn test_historical_agent_result_pairing_is_preserved() {
    let messages = vec![
        BaseMessage::ai_with_tool_calls(
            "",
            vec![ToolCallRequest::new(
                "historical-result",
                "AgentResult",
                json!({"task_id": "historical-task"}),
            )],
        ),
        BaseMessage::tool_result("historical-result", "已完成的历史结果"),
        BaseMessage::human("继续"),
    ];
    let expected = serialized(&messages);
    let repaired = crate::messages::tool_pairing::repair_model_tool_pairing(messages)
        .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(serialized(&repaired), expected);
    assert!(AgentModelBridge::convert_messages(&repaired).is_ok());
}

#[test]
fn missing_result_precedes_new_input_and_does_not_claim_execution_failure() {
    let repaired = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
        assistant(&["call-missing"]),
        BaseMessage::human("continue"),
    ])
    .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(repaired.len(), 3);
    match &repaired[1] {
        BaseMessage::Tool {
            tool_call_id,
            is_error,
            content,
            execution,
            ..
        } => {
            assert_eq!(tool_call_id, "call-missing");
            assert!(*is_error);
            assert!(execution.is_none());
            assert!(content.text_content().contains("unknown"));
            assert!(content
                .text_content()
                .contains("Do not automatically repeat"));
        }
        other => panic!("expected placeholder, got {other:?}"),
    }
    assert!(matches!(repaired[2], BaseMessage::Human { .. }));
    assert!(AgentModelBridge::convert_messages(&repaired).is_ok());
}

#[test]
fn valid_parallel_results_and_signed_content_are_unchanged() {
    let messages = vec![
        BaseMessage::ai_from_blocks(vec![
            ContentBlock::reasoning_with_signature("thinking", "signature"),
            ContentBlock::tool_use("first", "Read", json!({})),
            ContentBlock::tool_use("second", "Read", json!({})),
        ]),
        BaseMessage::tool_error("second", "actual error"),
        BaseMessage::tool_result("first", "actual output"),
        BaseMessage::human("continue"),
    ];
    let expected = serialized(&messages);
    assert_eq!(
        serialized(
            &crate::messages::tool_pairing::repair_model_tool_pairing(messages).expect(
                "the repair model tool pairing fixture result is required for this assertion"
            )
        ),
        expected
    );
}

#[test]
fn partial_parallel_results_keep_actual_evidence_and_fill_only_missing_ids() {
    let actual = BaseMessage::tool_result("second", "actual output");
    let expected = serialized(std::slice::from_ref(&actual));
    let repaired = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
        assistant(&["first", "second"]),
        actual,
    ])
    .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(serialized(&repaired[1..2]), expected);
    assert!(
        matches!(&repaired[2], BaseMessage::Tool { tool_call_id, is_error: true, .. } if tool_call_id == "first")
    );
    assert_eq!(
        serialized(
            &crate::messages::tool_pairing::repair_model_tool_pairing(repaired.clone())
                .expect("the clone fixture result is required for this assertion")
        ),
        serialized(&repaired)
    );
}

#[test]
fn misplaced_result_is_relocated_only_in_model_view_without_losing_content() {
    let actual = BaseMessage::tool_result("first", "actual output");
    let expected = serialized(std::slice::from_ref(&actual));
    let repaired = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
        assistant(&["first"]),
        BaseMessage::human("continue"),
        actual,
    ])
    .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(serialized(&repaired[1..2]), expected);
    assert!(matches!(repaired[2], BaseMessage::Human { .. }));
}

#[test]
fn ambiguous_or_orphan_history_fails_before_send() {
    for messages in [
        vec![assistant(&["same", "same"])],
        vec![assistant(&["same"]), assistant(&["same"])],
        vec![
            assistant(&["same"]),
            BaseMessage::tool_result("same", "one"),
            BaseMessage::tool_result("same", "two"),
        ],
        vec![BaseMessage::tool_result("orphan", "output")],
        vec![
            BaseMessage::tool_result("early", "output"),
            assistant(&["early"]),
        ],
    ] {
        assert!(crate::messages::tool_pairing::repair_model_tool_pairing(messages).is_err());
    }
}

#[test]
fn legacy_block_only_call_is_paired_and_cached_for_model_bridge() {
    let message: BaseMessage = serde_json::from_value(json!({
        "role": "assistant",
        "id": crate::messages::MessageId::new(),
        "content": [{"type": "tool_use", "id": "legacy", "name": "Read", "input": {}}]
    }))
    .expect("from_value must accept this test fixture representation");
    let repaired = crate::messages::tool_pairing::repair_model_tool_pairing(vec![message])
        .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(repaired[0].tool_calls()[0].id, "legacy");
    assert_eq!(repaired.len(), 2);
    assert!(AgentModelBridge::convert_messages(&repaired).is_ok());
}

#[test]
fn loaded_history_projection_does_not_modify_canonical_history() {
    let history = vec![assistant(&["missing"]), BaseMessage::human("continue")];
    let transcript = MessageTranscript::new().with_own_payloads(
        history
            .into_iter()
            .map(peri_acp_types::store::PersistedPayload::Message)
            .collect(),
    );
    let before = serialized(
        &transcript
            .visible_model_messages()
            .expect("the visible model messages fixture result is required for this assertion"),
    );
    for capabilities in [
        ProviderCapabilities::anthropic(),
        ProviderCapabilities::openai(),
    ] {
        let view = crate::agent::compact_v2::projection::render_persisted_llm_view(
            &transcript,
            &capabilities,
        )
        .expect("the render persisted llm view fixture result is required for this assertion");
        assert_eq!(view.len(), 3);
        assert!(AgentModelBridge::convert_messages(&view).is_ok());
        assert_eq!(
            serialized(&transcript.visible_model_messages().expect(
                "the visible model messages fixture result is required for this assertion"
            )),
            before
        );
    }
}

#[test]
fn anthropic_request_has_all_tool_results_immediately_after_each_call() {
    use peri_model::{AnthropicConfig, AnthropicModel, Model, ModelRequest, ModelRuntimeConfig};

    let mut transcript = MessageTranscript::new().with_ancestor(vec![assistant(&["inherited"])]);
    transcript.append_batch(vec![
        BaseMessage::human("continue after loading"),
        assistant(&["first", "second"]),
        BaseMessage::tool_result("second", "real output"),
        BaseMessage::human("continue again"),
    ]);
    let before = serialized(
        &transcript
            .visible_model_messages()
            .expect("the visible model messages fixture result is required for this assertion"),
    );
    let view = crate::agent::compact_v2::projection::render_persisted_llm_view(
        &transcript,
        &ProviderCapabilities::anthropic(),
    )
    .expect("the render persisted llm view fixture result is required for this assertion");
    let model = AnthropicModel::new(
        AnthropicConfig::new(
            "https://example.test/"
                .parse()
                .expect("the parse fixture result is required for this assertion"),
            "test",
            "claude-test",
        )
        .with_runtime(ModelRuntimeConfig::with_full_observation()),
    );
    let request = ModelRequest::new(
        AgentModelBridge::convert_messages(&view)
            .expect("the convert messages fixture result is required for this assertion"),
    );
    let prepared = model
        .prepare_request(&request)
        .expect("the prepare request fixture result is required for this assertion");
    let messages = prepared.body().as_value()["messages"]
        .as_array()
        .expect("the as array fixture result is required for this assertion");
    let mut checked_calls = 0;
    let paired_items = messages.iter().enumerate();
    for (index, message) in paired_items {
        if message["role"] != "assistant" {
            continue;
        }
        let content = message["content"]
            .as_array()
            .expect("the as array fixture result is required for this assertion");
        let block_items = content.iter().filter(|block| block["type"] == "tool_use");
        for block in block_items {
            let next = &messages[index + 1];
            assert_eq!(next["role"], "user");
            assert!(next["content"]
                .as_array()
                .expect("the as array fixture result is required for this assertion")
                .iter()
                .any(|result| {
                    result["type"] == "tool_result" && result["tool_use_id"] == block["id"]
                }));
            checked_calls += 1;
        }
    }
    assert_eq!(checked_calls, 3);
    assert_eq!(
        serialized(
            &transcript
                .visible_model_messages()
                .expect("the visible model messages fixture result is required for this assertion")
        ),
        before
    );
}

#[test]
fn conflicting_call_cache_fails_without_overwriting_original_content() {
    let message = BaseMessage::ai_with_tool_calls(
        MessageContent::blocks(vec![ContentBlock::tool_use("same", "Write", json!({}))]),
        vec![ToolCallRequest::new("same", "Read", json!({}))],
    );
    assert!(crate::messages::tool_pairing::repair_model_tool_pairing(vec![message]).is_err());
}

#[test]
fn duplicate_content_calls_are_rejected_even_when_cache_has_only_one() {
    let message = BaseMessage::ai_with_tool_calls(
        MessageContent::blocks(vec![
            ContentBlock::tool_use("same", "Read", json!({})),
            ContentBlock::tool_use("same", "Read", json!({})),
        ]),
        vec![ToolCallRequest::new("same", "Read", json!({}))],
    );
    assert!(crate::messages::tool_pairing::repair_model_tool_pairing(vec![message]).is_err());
}

#[test]
fn adjacent_inline_results_are_not_duplicated() {
    use peri_model::{AnthropicConfig, AnthropicModel, Model, ModelRequest};

    let messages = vec![
        assistant(&["inline"]),
        BaseMessage::human(MessageContent::blocks(vec![ContentBlock::tool_result(
            "inline",
            vec![ContentBlock::text("real output")],
            false,
        )])),
    ];
    let expected = serialized(&messages);
    let repaired = crate::messages::tool_pairing::repair_model_tool_pairing(messages)
        .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(serialized(&repaired), expected);
    let model = AnthropicModel::new(AnthropicConfig::new(
        "https://example.test/"
            .parse()
            .expect("the parse fixture result is required for this assertion"),
        "test",
        "claude-test",
    ));
    let request = ModelRequest::new(
        AgentModelBridge::convert_messages(&repaired)
            .expect("the convert messages fixture result is required for this assertion"),
    );
    let prepared = model
        .prepare_request(&request)
        .expect("the prepare request fixture result is required for this assertion");
    let body = prepared.body().as_value();
    let blocks = body["messages"][1]["content"]
        .as_array()
        .expect("the as array fixture result is required for this assertion");
    assert_eq!(blocks.len(), 1);
    assert_eq!(blocks[0]["tool_use_id"], "inline");
}

#[test]
fn inline_result_precedes_text_only_in_anthropic_request_view() {
    use peri_model::{AnthropicConfig, AnthropicModel, Model, ModelRequest};

    let transcript = MessageTranscript::new().with_own_payloads(vec![
        peri_acp_types::store::PersistedPayload::Message(assistant(&["inline"])),
        peri_acp_types::store::PersistedPayload::Message(BaseMessage::human(
            MessageContent::blocks(vec![
                ContentBlock::text("before"),
                ContentBlock::tool_result("inline", vec![ContentBlock::text("real output")], false),
                ContentBlock::text("after"),
            ]),
        )),
    ]);
    let canonical = serialized(
        &transcript
            .visible_model_messages()
            .expect("the visible model messages fixture result is required for this assertion"),
    );
    let view = crate::agent::compact_v2::projection::render_persisted_llm_view(
        &transcript,
        &ProviderCapabilities::anthropic(),
    )
    .expect("the render persisted llm view fixture result is required for this assertion");
    assert_eq!(
        serialized(
            &transcript
                .visible_model_messages()
                .expect("the visible model messages fixture result is required for this assertion")
        ),
        canonical
    );
    let model = AnthropicModel::new(AnthropicConfig::new(
        "https://example.test/"
            .parse()
            .expect("the parse fixture result is required for this assertion"),
        "test",
        "claude-test",
    ));
    let request = ModelRequest::new(
        AgentModelBridge::convert_messages(&view)
            .expect("the convert messages fixture result is required for this assertion"),
    );
    let prepared = model
        .prepare_request(&request)
        .expect("the prepare request fixture result is required for this assertion");
    let blocks = prepared.body().as_value()["messages"][1]["content"]
        .as_array()
        .expect("the as array fixture result is required for this assertion");
    assert_eq!(blocks.len(), 3);
    assert_eq!(blocks[0]["tool_use_id"], "inline");
    assert_eq!(blocks[1]["text"], "before");
    assert_eq!(blocks[2]["text"], "after");
}

#[test]
fn raw_inline_result_cannot_reach_anthropic_request() {
    let raw = BaseMessage::human(MessageContent::raw(vec![json!({
        "type": "tool_result",
        "tool_use_id": "raw",
        "content": [{"type": "text", "text": "real output"}],
        "is_error": false
    })]));
    let view =
        crate::messages::tool_pairing::repair_model_tool_pairing(vec![assistant(&["raw"]), raw])
            .expect("the repair model tool pairing fixture result is required for this assertion");
    let error = AgentModelBridge::convert_messages(&view).unwrap_err();
    assert!(error.to_string().contains("raw provider content"));
}

#[test]
fn incomplete_or_duplicate_inline_results_fail_before_send() {
    let inline = || {
        BaseMessage::human(MessageContent::blocks(vec![ContentBlock::tool_result(
            "first",
            vec![ContentBlock::text("real output")],
            false,
        )]))
    };
    for messages in [
        vec![assistant(&["first", "second"]), inline()],
        vec![
            assistant(&["first"]),
            inline(),
            BaseMessage::tool_result("first", "again"),
        ],
    ] {
        assert!(crate::messages::tool_pairing::repair_model_tool_pairing(messages).is_err());
    }
}

#[test]
fn fork_and_compaction_keep_visible_ancestor_gap_without_reviving_excluded_pair() {
    use peri_acp_types::store::MessageFlags;
    use std::collections::HashMap;

    let excluded_call = assistant(&["old"]);
    let excluded_result = BaseMessage::tool_result("old", "old output");
    let mut transcript = MessageTranscript::new()
        .with_ancestor(vec![assistant(&["inherited"])])
        .with_own_payloads(vec![
            peri_acp_types::store::PersistedPayload::Message(excluded_call.clone()),
            peri_acp_types::store::PersistedPayload::Message(excluded_result.clone()),
        ]);
    transcript.set_flags_batch(HashMap::from([
        (
            excluded_call.id(),
            MessageFlags {
                excluded: true,
                ..Default::default()
            },
        ),
        (
            excluded_result.id(),
            MessageFlags {
                excluded: true,
                ..Default::default()
            },
        ),
    ]));
    transcript.append(BaseMessage::human("summary and new input"));
    let canonical = serialized(
        &transcript
            .visible_model_messages()
            .expect("the visible model messages fixture result is required for this assertion"),
    );
    let view = crate::agent::compact_v2::projection::render_persisted_llm_view(
        &transcript,
        &ProviderCapabilities::anthropic(),
    )
    .expect("the render persisted llm view fixture result is required for this assertion");
    assert_eq!(view.len(), 3);
    assert!(
        matches!(&view[1], BaseMessage::Tool { tool_call_id, is_error: true, .. } if tool_call_id == "inherited")
    );
    assert_eq!(
        serialized(
            &transcript
                .visible_model_messages()
                .expect("the visible model messages fixture result is required for this assertion")
        ),
        canonical
    );
    assert!(AgentModelBridge::convert_messages(&view).is_ok());
}

#[test]
fn persisted_result_projection_and_interrupted_tail_share_the_repaired_view() {
    use crate::agent::compact_v2::projection::{
        MessageProjectionDirective, ProjectionAction, ProjectionActionEntry, ProjectionTarget,
        PROJECTION_POLICY_VERSION,
    };

    let completed_result = BaseMessage::tool_result("complete", "long output ".repeat(100));
    let result_id = completed_result.id();
    let mut transcript = MessageTranscript::new().with_own_payloads(vec![
        peri_acp_types::store::PersistedPayload::Message(assistant(&["complete"])),
        peri_acp_types::store::PersistedPayload::Message(completed_result),
        peri_acp_types::store::PersistedPayload::Message(assistant(&["interrupted"])),
    ]);
    transcript.set_flags_projection(
        result_id,
        MessageProjectionDirective {
            policy_version: PROJECTION_POLICY_VERSION,
            entries: vec![ProjectionActionEntry {
                message_id: result_id,
                target: ProjectionTarget::Message,
                action: ProjectionAction::CompactToolResult {
                    keep_head: 20,
                    keep_tail: 20,
                    preserve_recovery_handle: false,
                },
            }],
            superseded_by: None,
            ..Default::default()
        },
    );
    transcript.append(BaseMessage::human("continue"));
    let view = crate::agent::compact_v2::projection::render_persisted_llm_view(
        &transcript,
        &ProviderCapabilities::anthropic(),
    )
    .expect("the render persisted llm view fixture result is required for this assertion");
    assert_eq!(view.len(), 5);
    assert!(view[1].content().len() < 1_200);
    assert!(
        matches!(&view[3], BaseMessage::Tool { tool_call_id, is_error: true, .. } if tool_call_id == "interrupted")
    );
    assert!(matches!(view[4], BaseMessage::Human { .. }));
    assert!(AgentModelBridge::convert_messages(&view).is_ok());
}

#[test]
fn test_raw_inline_results_do_not_create_missing_result_placeholders() {
    let ai = BaseMessage::Ai {
        used_inputs: Vec::new(),
        id: crate::messages::MessageId::new(),
        content: MessageContent::raw(vec![
            json!({"type":"tool_use","id":"raw","name":"Read","input":{"path":"a.rs"}}),
        ]),
        tool_calls: Vec::new(),
    };
    let result = BaseMessage::human(MessageContent::raw(vec![
        json!({"type":"tool_result","id":"native-result-id","tool_use_id":"raw","content":[{"type":"text","text":"actual"}]}),
    ]));
    let result_id = result.id();
    let view = crate::messages::tool_pairing::repair_model_tool_pairing(vec![ai, result])
        .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(view.len(), 2);
    assert_eq!(view[1].id(), result_id);
    assert_eq!(view[0].tool_calls()[0].id, "raw");
    assert!(
        matches!(view[1].message_content(), MessageContent::Raw(values) if values[0]["id"] == "native-result-id")
    );
}

#[test]
fn test_raw_result_only_batch_can_cross_human_interjection_without_identity_loss() {
    let user = BaseMessage::human("keep this constraint in its original user order");
    let user_id = user.id();
    let result = BaseMessage::human(MessageContent::raw(vec![
        json!({"type":"tool_result","tool_use_id":"raw","content":"actual"}),
    ]));
    let result_id = result.id();
    let view = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
        assistant(&["raw"]),
        user,
        result,
    ])
    .expect("the repair model tool pairing fixture result is required for this assertion");
    assert_eq!(view.len(), 3);
    assert_eq!(view[1].id(), result_id);
    assert_eq!(view[2].id(), user_id);
    assert!(!view
        .iter()
        .any(|message| message.content().contains(MISSING_RESULT)));
}

#[test]
fn test_mixed_inline_relocation_is_explicit_protocol_dependency() {
    let result = BaseMessage::human(MessageContent::raw(vec![
        json!({"type":"tool_result","tool_use_id":"raw","content":"actual"}),
        json!({"type":"text","text":"newer user constraint"}),
    ]));
    let error = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
        assistant(&["raw"]),
        BaseMessage::human("earlier user constraint"),
        result,
    ])
    .unwrap_err();
    assert!(error.to_string().contains("protocol_dependency"));
    assert!(error.to_string().contains("reorder user content"));
}

#[test]
fn test_raw_and_standalone_duplicate_result_is_rejected() {
    let inline = BaseMessage::human(MessageContent::raw(vec![
        json!({"type":"tool_result","tool_use_id":"raw","content":"actual"}),
    ]));
    let error = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
        assistant(&["raw"]),
        inline,
        BaseMessage::tool_result("raw", "duplicate"),
    ])
    .unwrap_err();
    assert!(error.to_string().contains("duplicate result for raw"));
}

#[test]
fn inline_result_message_cannot_be_moved_across_its_other_call_batch() {
    let raw = vec![
        json!({"type":"tool_result","tool_use_id":"a","content":[{"type":"text","text":"first"}]}),
        json!({"type":"tool_result","tool_use_id":"b","content":[{"type":"text","text":"second"}]}),
    ];
    let typed = raw
        .iter()
        .map(|value| {
            serde_json::from_value(value.clone())
                .expect("from_value must accept this test fixture representation")
        })
        .collect();
    for content in [MessageContent::Raw(raw), MessageContent::Blocks(typed)] {
        let error = crate::messages::tool_pairing::repair_model_tool_pairing(vec![
            assistant(&["a"]),
            assistant(&["b"]),
            BaseMessage::human(content),
        ])
        .unwrap_err();
        assert!(error.to_string().contains("protocol_dependency"));
        assert!(error
            .to_string()
            .contains("multiple assistant call batches"));
    }
}
