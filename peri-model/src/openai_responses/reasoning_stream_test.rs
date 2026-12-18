//! End-to-end checks of Responses reasoning visibility, retry and replay.
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use futures::StreamExt;
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;

use super::{completed, config, decoder, feed, fragmented, request, request_test, QueueTransport};
use crate::{Model, ModelMessage, ModelRequest, ModelStreamEvent, ResponsesModel, ToolResult};

#[tokio::test]
async fn mixed_reasoning_keeps_indices_and_streams_separate_in_either_order() {
    let start = json!({"type":"response.output_item.added","output_index":0,
        "item":{"type":"reasoning","id":"r","summary":[]}});
    let summary = json!({"type":"response.reasoning_summary_text.delta","output_index":0,
        "item_id":"r","summary_index":0,"delta":"sum"});
    let raw = json!({"type":"response.reasoning_text.delta","output_index":0,
        "item_id":"r","content_index":0,"delta":"ra"});
    let done = json!({"type":"response.reasoning_text.done","output_index":0,
        "item_id":"r","content_index":0,"text":"raw"});
    let item = json!({"id":"r","type":"reasoning",
        "summary":[{"type":"summary_text","text":"summary"}],
        "content":[{"type":"reasoning_text","text":"raw"},{"type":"reasoning_text","text":"第二段"}]});
    for mut frames in [
        vec![start.clone(), raw.clone(), summary.clone(), done.clone()],
        vec![start, summary, raw, done],
        vec![],
    ] {
        frames.push(json!({"type":"response.output_item.done","output_index":0,"item":item}));
        frames.push(completed(vec![item.clone()]));
        let chunks: Vec<_> = frames.into_iter().flat_map(fragmented).collect();
        for enabled in [false, true] {
            let transport = Arc::new(QueueTransport {
                responses: Mutex::new(VecDeque::from([chunks.clone()])),
                requests: Mutex::new(Vec::new()),
            });
            let config = if enabled {
                config().with_raw_reasoning_events(true)
            } else {
                config()
            };
            let model = ResponsesModel::with_transport(config, transport);
            let mut stream = model
                .stream(ModelRequest::default(), CancellationToken::new())
                .await
                .unwrap();
            let mut visible = String::new();
            let mut parts = [String::new(), String::new()];
            let result = loop {
                match stream.next().await.unwrap().unwrap() {
                    ModelStreamEvent::ReasoningDelta { text } => visible.push_str(&text),
                    ModelStreamEvent::RawReasoningDelta {
                        output_index,
                        item_id,
                        content_index,
                        text,
                    } => {
                        assert_eq!(output_index, 0);
                        assert_eq!(item_id.as_deref(), Some("r"));
                        parts[content_index].push_str(&text);
                    }
                    ModelStreamEvent::Usage(_) => {}
                    ModelStreamEvent::Completed(result) => break result,
                    other => panic!("unexpected {other:?}"),
                }
            };
            assert_eq!(visible, "summary");
            assert_eq!(
                parts,
                if enabled {
                    ["raw", "第二段"]
                } else {
                    ["", ""]
                }
            );
            let ModelMessage::Assistant { content, .. } = result.message() else {
                unreachable!()
            };
            assert!(matches!(content.as_slice(), [
                crate::ContentBlock::Reasoning { text, .. },
                crate::ContentBlock::ProviderState { data, .. }
            ] if text == "summary" && data["items"][0] == item));
        }
    }
}

#[test]
fn hidden_raw_deltas_must_match_completed_content() {
    for content in [
        None,
        Some(Value::Null),
        Some(json!([])),
        Some(json!([{"type":"reasoning_text","text":"different"}])),
    ] {
        let (decode, _) = decoder();
        let mut item = json!({"type":"reasoning","id":"r","summary":[]});
        feed(
            &decode,
            json!({"type":"response.output_item.added","output_index":0,"item":item}),
        )
        .unwrap();
        feed(
            &decode,
            json!({"type":"response.reasoning_text.delta","output_index":0,
            "item_id":"r","content_index":0,"delta":"raw"}),
        )
        .unwrap();
        if let Some(content) = content {
            item["content"] = content;
        }
        assert!(feed(&decode, completed(vec![item])).is_err());
    }
}

#[tokio::test]
async fn complete_does_not_restore_truncated_reasoning_before_replay() {
    let message = json!({"id":"m","type":"message","role":"assistant","status":"completed",
        "content":[{"type":"output_text","text":"ready"}]});
    let call = json!({"id":"f","type":"function_call","status":"completed","name":"read_file",
        "call_id":"call_a","arguments":"{\"path\":\"a.txt\"}"});
    for (kept, reason, next) in [
        (
            message,
            crate::StopReason::MaxTokens,
            ModelMessage::user_text("continue"),
        ),
        (
            call,
            crate::StopReason::ToolUse,
            ModelMessage::tool_result(ToolResult::success("call_a", "read_file", "contents")),
        ),
    ] {
        let chunks = [
            json!({"type":"response.output_item.done","output_index":0,"item":kept}),
            json!({"type":"response.output_item.added","output_index":1,
                "item":{"type":"reasoning","id":"r","summary":[],"content":[]}}),
            json!({"type":"response.reasoning_summary_text.delta","output_index":1,
                "item_id":"r","summary_index":0,"delta":"partial summary"}),
            json!({"type":"response.reasoning_text.delta","output_index":1,
                "item_id":"r","content_index":0,"delta":"partial raw"}),
            json!({"type":"response.incomplete","response":{"id":"resp_a","status":"incomplete",
                "incomplete_details":{"reason":"max_output_tokens"},"output":[kept]}}),
        ]
        .into_iter()
        .flat_map(fragmented)
        .collect();
        let transport = Arc::new(QueueTransport {
            responses: Mutex::new(VecDeque::from([chunks])),
            requests: Mutex::new(Vec::new()),
        });
        let model = ResponsesModel::with_transport(config(), transport);
        let mut request = ModelRequest::new(vec![ModelMessage::user_text("read a.txt")])
            .with_tools(vec![request_test::tool()]);
        let response = model
            .complete(request.clone(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(response.stop_reason(), &reason);
        let ModelMessage::Assistant { content, .. } = response.message() else {
            panic!("expected assistant")
        };
        assert!(!content
            .iter()
            .any(|block| matches!(block, crate::ContentBlock::Reasoning { .. })));
        request.messages.extend([response.message().clone(), next]);
        let built = request::build_request(&config(), &request).unwrap();
        let input = built.body["input"].as_array().unwrap();
        assert_eq!(input.len(), 3);
        assert_eq!(input[1], kept);
    }
}

fn raw_retry_fixture(enabled: bool) -> (ResponsesModel, Arc<QueueTransport>) {
    let partial: Vec<_> = [
        json!({"type":"response.output_item.added","output_index":0,
            "item":{"id":"r","type":"reasoning","summary":[]}}),
        json!({"type":"response.reasoning_text.delta","output_index":0,"item_id":"r",
            "content_index":0,"delta":"raw"}),
    ]
    .into_iter()
    .flat_map(fragmented)
    .collect();
    let transport = Arc::new(QueueTransport {
        responses: Mutex::new(VecDeque::from([partial, fragmented(completed(vec![]))])),
        requests: Mutex::new(Vec::new()),
    });
    let retry = crate::RetryConfig::default()
        .with_max_attempts(2)
        .with_base_delay(std::time::Duration::ZERO);
    let config = config()
        .with_raw_reasoning_events(enabled)
        .with_runtime(crate::ModelRuntimeConfig::default().with_retry(retry));
    let model = ResponsesModel::with_transport(config, transport.clone());
    (model, transport)
}

#[tokio::test]
async fn complete_retries_after_raw_only_interruption_even_when_streaming_raw_is_enabled() {
    for enabled in [false, true] {
        let (model, transport) = raw_retry_fixture(enabled);
        let response = model
            .complete(ModelRequest::default(), CancellationToken::new())
            .await
            .expect("complete never delivers raw deltas to its caller");
        assert_eq!(response.stop_reason(), &crate::StopReason::EndTurn);
        assert_eq!(transport.requests.lock().unwrap().len(), 2);
    }
}

#[tokio::test]
async fn only_delivered_reasoning_prevents_transparent_retry() {
    for enabled in [false, true] {
        let (model, transport) = raw_retry_fixture(enabled);
        let events: Vec<_> = model
            .stream(ModelRequest::default(), CancellationToken::new())
            .await
            .unwrap()
            .collect()
            .await;
        if enabled {
            assert!(matches!(
                events.as_slice(),
                [
                    Ok(ModelStreamEvent::RawReasoningDelta { .. }),
                    Ok(ModelStreamEvent::Interrupted { .. })
                ]
            ));
            assert_eq!(transport.requests.lock().unwrap().len(), 1);
        } else {
            assert!(matches!(
                events.as_slice(),
                [
                    Ok(ModelStreamEvent::Usage(_)),
                    Ok(ModelStreamEvent::Completed(_))
                ]
            ));
            assert_eq!(transport.requests.lock().unwrap().len(), 2);
        }
    }
}

#[test]
fn completed_response_rejects_unfinished_reasoning() {
    for status in ["incomplete", "in_progress", "failed"] {
        let (decode, _) = decoder();
        let item = json!({"type":"reasoning","id":"r","status":status,"summary":[],
            "content":[{"type":"reasoning_text","text":"partial"}]});
        assert!(feed(&decode, completed(vec![item])).is_err());
    }
}
