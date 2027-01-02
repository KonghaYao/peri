//! The old Micro suite now enforces the wire contract of asynchronous
//! compaction: unconsumed original inputs survive reload on both adapters.
//! Prepared model calls never leave this process.
use peri_acp_types::store::{deserialize_persisted_payload, serialize_persisted_payload};
use peri_agent::agent::compact_v2::ProviderCapabilities;
use peri_agent::agent::model_bridge::AgentModelBridge;
use peri_agent::agent::ReactLLM;
use peri_agent::messages::{BaseMessage, ToolCallRequest};
use peri_agent::session::MessageTranscript;
use peri_model::{AnthropicConfig, AnthropicModel, Model, OpenAiConfig, OpenAiModel};
use serde_json::{json, Value};
use std::sync::Arc;

fn model(anthropic: bool) -> (AgentModelBridge, ProviderCapabilities) {
    let endpoint = "http://127.0.0.1:9/no-network"
        .parse()
        .expect("the parse fixture result is required for this assertion");
    let (model, caps): (Arc<dyn Model>, _) = if anthropic {
        (
            Arc::new(AnthropicModel::new(
                AnthropicConfig::new(endpoint, "fixture", "claude-fixture").without_cache(),
            )),
            ProviderCapabilities::anthropic(),
        )
    } else {
        (
            Arc::new(OpenAiModel::new(OpenAiConfig::new(
                endpoint,
                "fixture",
                "openai-fixture",
            ))),
            ProviderCapabilities::openai(),
        )
    };
    (
        AgentModelBridge::new(model).with_system("Trusted system."),
        caps,
    )
}

fn wire(
    bridge: &AgentModelBridge,
    transcript: &MessageTranscript,
    caps: &ProviderCapabilities,
) -> Value {
    let messages =
        peri_agent::agent::compact_v2::projection::render_persisted_llm_view(transcript, caps)
            .expect("the render persisted llm view fixture result is required for this assertion");
    bridge
        .prepare_reasoning(&messages, &[])
        .expect("the prepare reasoning fixture result is required for this assertion")
        .checkpoint()["body"]
        .clone()
}

fn calls(body: &Value, anthropic: bool) -> Vec<(String, Value)> {
    let mut calls = Vec::new();
    let message_items = body["messages"]
        .as_array()
        .expect("the as array fixture result is required for this assertion");
    for message in message_items {
        if anthropic {
            let block_items = message["content"].as_array().into_iter().flatten();
            for block in block_items {
                if block["type"] == "tool_use" {
                    calls.push((
                        block["id"]
                            .as_str()
                            .expect("the as str fixture result is required for this assertion")
                            .into(),
                        block["input"].clone(),
                    ));
                }
            }
        } else {
            let call_items = message["tool_calls"].as_array().into_iter().flatten();
            for call in call_items {
                calls.push((
                    call["id"]
                        .as_str()
                        .expect("the as str fixture result is required for this assertion")
                        .into(),
                    serde_json::from_str(
                        call["function"]["arguments"]
                            .as_str()
                            .expect("the as str fixture result is required for this assertion"),
                    )
                    .expect("from_str must accept this test fixture representation"),
                ));
            }
        }
    }
    calls
}

fn results(body: &Value, anthropic: bool) -> Vec<String> {
    let mut ids = Vec::new();
    let message_items_2 = body["messages"]
        .as_array()
        .expect("the as array fixture result is required for this assertion");
    for message in message_items_2 {
        if anthropic {
            let block_items_2 = message["content"].as_array().into_iter().flatten();
            for block in block_items_2 {
                if block["type"] == "tool_result" {
                    ids.push(
                        block["tool_use_id"]
                            .as_str()
                            .expect("the as str fixture result is required for this assertion")
                            .into(),
                    );
                }
            }
        } else if message["role"] == "tool" {
            ids.push(
                message["tool_call_id"]
                    .as_str()
                    .expect("the as str fixture result is required for this assertion")
                    .into(),
            );
        }
    }
    ids
}

#[test]
fn restored_direct_results_and_late_input_reach_each_adapter_unchanged() {
    let mut transcript = MessageTranscript::new();
    let user = transcript.append(BaseMessage::human("inspect both paths"));
    let args = json!({"path":"data/one"});
    let second_args = json!({"path":"data/two"});
    transcript.append(BaseMessage::ai_with_tool_calls(
        "",
        vec![
            ToolCallRequest::new("one", "Read", args.clone()),
            ToolCallRequest::new("two", "Read", second_args.clone()),
        ],
    ));
    let result = transcript.append(BaseMessage::tool_result("one", "first-observation"));
    let error = transcript.append(BaseMessage::tool_error("two", "second-read-denied"));
    let steer = transcript.append(BaseMessage::human("report both outcomes"));
    let payloads = transcript
        .active_payloads()
        .iter()
        .map(|payload| {
            let encoded = serialize_persisted_payload(payload).unwrap();
            deserialize_persisted_payload(&encoded).unwrap()
        })
        .collect();
    let restored = MessageTranscript::new().with_own_payloads(payloads);
    let protected = [user, result, error, steer]
        .into_iter()
        .collect::<std::collections::HashSet<_>>();
    for anthropic in [false, true] {
        let (bridge, caps) = model(anthropic);
        let body = wire(&bridge, &restored, &caps);
        assert_eq!(
            calls(&body, anthropic),
            vec![
                ("one".into(), args.clone()),
                ("two".into(), second_args.clone())
            ]
        );
        assert_eq!(results(&body, anthropic), ["one", "two"]);
        let text = body.to_string();
        for marker in [
            "inspect both paths",
            "first-observation",
            "second-read-denied",
            "report both outcomes",
        ] {
            assert_eq!(
                text.matches(marker).count(),
                1,
                "marker {marker} lost or duplicated"
            );
        }
        // Preparing a request does not acknowledge it.
        assert_eq!(restored.compact_protected_ids(), protected);
    }
}
