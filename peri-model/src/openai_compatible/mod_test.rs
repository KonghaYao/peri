use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use async_trait::async_trait;
use futures::{stream, StreamExt};
use serde_json::{json, Value};
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;
use crate::transport::HttpBody;
use crate::transport::HttpRequest;
use crate::transport::HttpResponse;
use crate::transport::HttpTransport;
use crate::ContentBlock;
use crate::JsonObject;
use crate::Model;
use crate::ModelMessage;
use crate::ModelRequest;
use crate::ModelResult;
use crate::ModelRuntimeConfig;
use crate::ModelStreamEvent;
use crate::RetryConfig;
use crate::RetryableErrorClasses;
use crate::StopReason;
use crate::ToolCall;
use crate::ToolDefinition;
use crate::ToolResult;

use super::request as request_functions;
use super::OpenAiConfig;
use super::OpenAiModel;

#[derive(Default)]
struct FakeTransport {
    bodies: Mutex<Vec<Value>>,
    responses: Mutex<Vec<FakeResponse>>,
}

struct FakeResponse {
    status: u16,
    request_id: Option<String>,
    chunks: Vec<ModelResult<Vec<u8>>>,
}

impl FakeTransport {
    fn with_response(response: FakeResponse) -> Self {
        Self {
            bodies: Mutex::new(Vec::new()),
            responses: Mutex::new(vec![response]),
        }
    }

    fn bodies(&self) -> Vec<Value> {
        self.bodies.lock().expect("lock available").clone()
    }
}

#[async_trait]
impl HttpTransport for FakeTransport {
    async fn send(
        &self,
        request: HttpRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<HttpResponse> {
        let body = request
            .request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .expect("JSON request body")
            .to_vec();
        self.bodies
            .lock()
            .expect("lock available")
            .push(serde_json::from_slice(&body).expect("valid request JSON"));
        let response = self.responses.lock().expect("lock available").remove(0);
        let body: HttpBody = Box::pin(stream::iter(response.chunks));
        Ok(HttpResponse::new(
            response.status,
            response.request_id,
            body,
            cancellation,
        ))
    }
}

fn config(model: &str) -> OpenAiConfig {
    OpenAiConfig::new(
        Url::parse("https://proxy.example.test/v1/").expect("valid endpoint"),
        "test-credential",
        model,
    )
    .with_runtime(
        ModelRuntimeConfig::default().with_retry(
            RetryConfig::default()
                .with_max_attempts(1)
                .with_base_delay(Duration::ZERO)
                .with_jitter(false),
        ),
    )
}

#[test]
fn switching_from_responses_omits_opaque_state_and_keeps_typed_calls() {
    let request = ModelRequest::new(vec![ModelMessage::assistant(
        vec![
            ContentBlock::text("visible"),
            ContentBlock::ProviderState {
                provider: "openai_responses".into(),
                data: json!({"items":[{"type":"reasoning","encrypted_content":"foreign-opaque"}]}),
            },
        ],
        vec![ToolCall::new(
            "call_1",
            "Read",
            JsonObject::from_value(json!({"path":"a"})).unwrap(),
        )],
    )]);
    let body = request_functions::body_for_test(&config("test-model"), &request);
    let encoded = body.to_string();
    assert!(!encoded.contains("foreign-opaque"));
    assert!(!encoded.contains("provider_state"));
    assert!(encoded.contains("visible"));
    assert_eq!(body["messages"][0]["tool_calls"][0]["id"], "call_1");
}

/// 关闭 Protocol 分类重试的配置，用于 fail-closed 分类断言（保留原始协议错误而非
/// `RetryExhausted(Protocol)`）。
fn config_without_protocol_retry(model: &str) -> OpenAiConfig {
    OpenAiConfig::new(
        Url::parse("https://proxy.example.test/v1/").expect("valid endpoint"),
        "test-credential",
        model,
    )
    .with_runtime(
        ModelRuntimeConfig::default().with_retry(
            RetryConfig::default()
                .with_max_attempts(1)
                .with_base_delay(Duration::ZERO)
                .with_jitter(false)
                .with_retryable_error_classes(
                    RetryableErrorClasses::default().with_protocol(false),
                ),
        ),
    )
}

fn request() -> ModelRequest {
    let schema = JsonObject::from_value(json!({
        "type": "object",
        "properties": { "path": { "type": "string" } },
    }))
    .expect("object");
    ModelRequest::new(vec![
        ModelMessage::system_text("base system"),
        ModelMessage::system_text(format!("second system {SYSTEM_PROMPT_DYNAMIC_BOUNDARY}")),
        ModelMessage::user_text("read file"),
        ModelMessage::assistant(
            vec![
                ContentBlock::reasoning("previous reasoning"),
                ContentBlock::text("working"),
            ],
            vec![ToolCall::new(
                "call_1",
                "Read",
                JsonObject::from_value(json!({ "path": "a.rs" })).expect("object"),
            )],
        ),
        ModelMessage::tool_result(ToolResult::success("call_1", "Read", "file contents")),
    ])
    .with_tools(vec![
        ToolDefinition::new("Read", schema).with_description("read a file")
    ])
    .with_max_tokens(123)
}

#[test]
fn request_contract_preserves_system_tools_tool_results_and_reasoning() {
    let body = request_functions::body_for_test(&config("deepseek-r1"), &request());
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(
        messages[0],
        json!({ "role": "system", "content": "base system\n\nsecond system " })
    );
    assert_eq!(
        messages[1],
        json!({ "role": "user", "content": "read file" })
    );
    assert_eq!(messages[2]["reasoning_content"], "previous reasoning");
    assert_eq!(messages[2]["tool_calls"][0]["function"]["name"], "Read");
    assert_eq!(
        messages[2]["tool_calls"][0]["function"]["arguments"],
        "{\"path\":\"a.rs\"}"
    );
    assert_eq!(
        messages[3],
        json!({
            "role": "tool",
            "tool_call_id": "call_1",
            "content": "file contents",
        })
    );
    assert_eq!(body["tools"][0]["type"], "function");
    assert_eq!(body["tools"][0]["function"]["parameters"]["type"], "object");
    assert_eq!(body["tool_choice"], "auto");
    assert_eq!(body["max_tokens"], 123);
    assert_eq!(body["stream"], true);
}

#[test]
fn system_cache_transport_tokens_are_stripped_without_changing_other_bytes() {
    let first = format!(
        "BASE-STATIC{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\n\nBASE-DYNAMIC{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}"
    );
    let request = ModelRequest::new(vec![
        ModelMessage::system_text(first),
        ModelMessage::system_text("REQUEST-MIDDLEWARE"),
        ModelMessage::user_text("go"),
    ]);
    let body = request_functions::body_for_test(&config("gpt-4o"), &request);
    let expected = "BASE-STATIC\n\nBASE-DYNAMIC\n\nREQUEST-MIDDLEWARE";

    assert_eq!(body["messages"][0]["content"], expected);
    let serialized = serde_json::to_string(&body).expect("body serializes");
    assert!(!serialized.contains(SYSTEM_PROMPT_DYNAMIC_BOUNDARY));
    assert!(!serialized.contains("cache_control"));
}

#[test]
fn prepared_body_keeps_existing_prefix_stable_when_tool_round_is_appended() {
    let before_request = request();
    let mut after_request = before_request.clone();
    after_request.messages.push(ModelMessage::assistant(
        vec![ContentBlock::text("next step")],
        vec![ToolCall::new(
            "call_2",
            "Read",
            JsonObject::from_value(json!({ "path": "b.rs" })).expect("object"),
        )],
    ));
    after_request
        .messages
        .push(ModelMessage::tool_result(ToolResult::success(
            "call_2",
            "Read",
            "next file contents",
        )));

    let before = request_functions::body_for_test(&config("gpt-5.6-sol"), &before_request);
    let after = request_functions::body_for_test(&config("gpt-5.6-sol"), &after_request);

    assert_eq!(before["messages"][0], after["messages"][0]);
    assert_eq!(before.get("tools"), after.get("tools"));
    let before_messages = before["messages"].as_array().expect("messages array");
    let after_messages = after["messages"].as_array().expect("messages array");
    assert_eq!(after_messages.len(), before_messages.len() + 2);
    {
        let indexed_before_messages = before_messages.iter().enumerate();
        for (index, message) in indexed_before_messages {
            assert_eq!(
                serde_json::to_vec(message).expect("message serializes"),
                serde_json::to_vec(&after_messages[index]).expect("message serializes"),
                "existing prepared message element {index} must stay byte-identical"
            );
        }
    }
}

#[test]
fn request_contract_requests_usage_and_covers_provider_options() {
    let qwen = request_functions::body_for_test(&config("qwen3"), &request());
    assert_eq!(qwen["stream_options"], json!({ "include_usage": true }));

    // 所有 OpenAI 兼容模型都必须显式请求 usage，不能依赖上游默认返回；
    // 经网关时客户端不请求就会被隐藏（OpenAI 流式契约）。
    let plain = request_functions::body_for_test(&config("gpt-5.6-sol"), &request());
    assert_eq!(plain["stream_options"], json!({ "include_usage": true }));

    let kimi = request_functions::body_for_test(
        &config("kimi-k2")
            .with_thinking_enabled(true)
            .with_reasoning_effort("high"),
        &request(),
    );
    assert_eq!(kimi["thinking"], json!({ "type": "enabled" }));
    assert!(kimi.get("reasoning_effort").is_none());

    let metadata = request_functions::body_for_test(
        &config("litellm").with_thinking_content(true),
        &ModelRequest {
            session_id: Some("session-1".into()),
            ..request()
        },
    );
    assert_eq!(metadata["metadata"], json!({ "session_id": "session-1" }));
    assert_eq!(metadata["messages"][2]["content"][0]["type"], "thinking");
}

#[test]
fn config_debug_preserves_credential() {
    let rendered = format!("{:?}", config("gpt-4o"));
    assert!(rendered.contains("test-credential"));
    assert!(!rendered.contains("[REDACTED]"));
}

#[test]
fn config_debug_preserves_all_endpoint_components() {
    let config = OpenAiConfig::new(
        Url::parse("https://user:sk-live-secret@api.example.test/v1?api_key=secret#fragment")
            .expect("valid endpoint"),
        "test-credential",
        "gpt-4o",
    );

    let rendered = format!("{config:?}");

    assert!(!rendered.contains("[REDACTED]"));
    for sensitive_fragment in [
        "user",
        "sk-live-secret",
        "v1",
        "api_key=secret",
        "fragment",
        "test-credential",
    ] {
        assert!(
            rendered.contains(sensitive_fragment),
            "Debug output exposed {sensitive_fragment:?}: {rendered}"
        );
    }
}

#[test]
fn chat_completions_endpoint_preserves_base_path_without_trailing_slash() {
    for (base_url, expected_endpoint) in [
        ("https://host/v1", "https://host/v1/chat/completions"),
        ("https://host/v1/", "https://host/v1/chat/completions"),
        (
            "https://host/custom/openai/v1",
            "https://host/custom/openai/v1/chat/completions",
        ),
    ] {
        let endpoint = super::request::chat_completions_endpoint(
            &Url::parse(base_url).expect("valid endpoint"),
        )
        .expect("chat completions endpoint");

        assert_eq!(endpoint.as_str(), expected_endpoint);
    }
}

#[test]
fn chat_completions_endpoint_preserves_userinfo_and_query() {
    let endpoint = super::request::chat_completions_endpoint(
        &Url::parse("https://user:password@api.example.test/v1?api_key=secret#fragment").unwrap(),
    )
    .unwrap();
    assert_eq!(
        endpoint.as_str(),
        "https://user:password@api.example.test/v1/chat/completions?api_key=secret#fragment"
    );
}

#[tokio::test]
async fn prepared_body_and_sent_body_share_one_request_builder() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(b"data: {\"id\":\"resp-1\",\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n".to_vec())],
    }));
    let model = OpenAiModel::with_transport(config("gpt-4o"), transport.clone());
    let request = request();
    let prepared = model.prepare_request(&request).expect("prepared request");
    let events = model
        .stream(request, CancellationToken::new())
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await;

    assert!(events.iter().all(ModelResult::is_ok));
    assert_eq!(transport.bodies(), vec![prepared.body().as_value().clone()]);
}

#[tokio::test]
async fn stream_eof_without_done_after_delta_is_interrupted_without_retry() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(
            b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n".to_vec(),
        )],
    }));
    let model = OpenAiModel::with_transport(config("gpt-4o"), transport.clone());
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await;

    assert!(matches!(
        events.as_slice(),
        [
            Ok(ModelStreamEvent::TextDelta { text }),
            Ok(ModelStreamEvent::Interrupted { error, attempts: 1, .. }),
        ] if text == "partial" && error.provider() == Some("openai-compatible")
    ));
    assert!(events
        .iter()
        .all(|event| !matches!(event, Ok(ModelStreamEvent::Completed(_)))));
    assert_eq!(transport.bodies().len(), 1);
}

#[tokio::test]
async fn stream_invalid_utf8_is_provider_protocol_error_without_completed() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(b"data: \xff\n\n".to_vec())],
    }));
    let model =
        OpenAiModel::with_transport(config_without_protocol_retry("gpt-4o"), transport.clone());
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await;

    assert!(matches!(
        events.as_slice(),
        [Err(error)]
            if error.protocol_error().map(|error| error.kind())
                == Some(crate::ProtocolErrorKind::Provider)
    ));
    assert!(events
        .iter()
        .all(|event| !matches!(event, Ok(ModelStreamEvent::Completed(_)))));
    assert_eq!(transport.bodies().len(), 1);
}

async fn assert_partial_stream_interrupted(first: &[u8], tail: &[u8]) {
    // 同一 wire 内容的恢复行为不得取决于 HTTP chunk 是否合并。
    for chunks in [
        vec![[first, tail].concat()],
        vec![first.to_vec(), tail.to_vec()],
    ] {
        let transport = Arc::new(FakeTransport::with_response(FakeResponse {
            status: 200,
            request_id: None,
            chunks: chunks.into_iter().map(Ok).collect(),
        }));
        let model = OpenAiModel::with_transport(config("test-model"), transport.clone());
        let events = model
            .stream(
                ModelRequest::new(vec![ModelMessage::user_text("go")]),
                CancellationToken::new(),
            )
            .await
            .expect("stream")
            .collect::<Vec<_>>()
            .await;
        assert!(
            matches!(
                events.as_slice(),
                [
                    Ok(ModelStreamEvent::TextDelta { text }),
                    Ok(ModelStreamEvent::Interrupted { error, attempts: 1, max_attempts: 1 }),
                ] if text == "partial"
                    && error.protocol_error().map(|error| error.kind()) == Some(crate::ProtocolErrorKind::Provider)
            ),
            "部分正文必须先交付，再以可续跑的中断终止：{events:?}"
        );
        assert_eq!(transport.bodies().len(), 1, "已产生正文的请求不得重放");
    }
}

/// [回归测试] DONE 只结束 SSE，缺少 finish_reason 的部分回复不得判为正常完成。
#[tokio::test]
async fn test_stream_interruption_done_without_finish_reason() {
    assert_partial_stream_interrupted(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
        b"data: [DONE]\n\n",
    )
    .await;
}

/// [回归测试] 空白 finish_reason 不能作为完成证据，也不能绕过中断续跑。
#[tokio::test]
async fn test_stream_interruption_done_with_blank_finish_reason() {
    for reason in ["  ", "", "\t\n"] {
        let first = format!(
            "data: {}\n\n",
            json!({"choices": [{"delta": {"content": "partial"}, "finish_reason": reason}]})
        );
        assert_partial_stream_interrupted(first.as_bytes(), b"data: [DONE]\n\n").await;
    }
}

/// [回归测试] 流内 error 不能当成无 choices 的空帧忽略，即使此前已收到 finish_reason。
#[tokio::test]
async fn test_stream_interruption_in_band_error() {
    assert_partial_stream_interrupted(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":\"stop\"}]}\n\n",
        b"data: {\"error\":{\"message\":\"upstream failed\"}}\n\ndata: [DONE]\n\n",
    ).await;
}

/// [回归测试] 同一 HTTP chunk 后续 JSON 解码失败不得丢弃前面已解码的正文。
#[tokio::test]
async fn test_stream_interruption_preserves_text_before_malformed_frame() {
    assert_partial_stream_interrupted(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        b"data: {invalid\n\n",
    )
    .await;
}

/// [回归测试] 同一 HTTP chunk 后续 UTF-8 损坏不得撤销前面的完整 SSE 事件。
#[tokio::test]
async fn test_stream_interruption_preserves_text_before_invalid_utf8() {
    assert_partial_stream_interrupted(
        b"data: {\"choices\":[{\"delta\":{\"content\":\"partial\"}}]}\n\n",
        b"data: \xff\n\n",
    )
    .await;
}

#[tokio::test]
async fn test_stream_done_completes_once_and_ignores_following_frames() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![
            Ok(concat!(
                "data: {\"id\":\"resp-done\",\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
                "data: [DONE]\n\n",
                "data: invalid-json-after-done\n\n"
            )
            .as_bytes()
            .to_vec()),
            Ok(b"data: [DONE]\n\ndata: another-invalid-frame\n\n".to_vec()),
        ],
    }));
    let model = OpenAiModel::with_transport(config("qwen3"), transport.clone());
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("应建立生产同步 decoder 流")
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<ModelResult<Vec<_>>>()
        .expect("DONE 后的无效帧不应再进入 decoder");
    assert!(
        matches!(
            events.as_slice(),
            [ModelStreamEvent::TextDelta { text }, ModelStreamEvent::Completed(response)]
                if text == "answer" && response.assistant_text().as_deref() == Some("answer")
        ),
        "DONE 应将已解码内容结算为唯一 Completed 并终止流"
    );
    assert_eq!(transport.bodies().len(), 1, "DONE 后不得重新发起请求");
}

#[tokio::test]
async fn stream_emits_completed_after_trailing_qwen_usage() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(concat!(
            "data: {\"id\":\"chatcmpl-usage\",\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        )
        .as_bytes()
        .to_vec())],
    }));
    let model = OpenAiModel::with_transport(config("qwen3"), transport);
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<ModelResult<Vec<_>>>()
        .expect("valid events");

    assert!(matches!(
        events.as_slice(),
        [
            ModelStreamEvent::TextDelta { text },
            ModelStreamEvent::Usage(usage),
            ModelStreamEvent::Completed(response),
        ] if text == "answer"
            && usage.input_tokens == 3
            && usage.output_tokens == 5
            && response.usage() == Some(usage)
    ));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ModelStreamEvent::Completed(_)))
            .count(),
        1
    );
}

#[tokio::test]
async fn stream_filter_blocks_partial_or_overwritten_call() {
    for (arguments, tail) in [
        ("{", "data: [DONE]\n\n"),
        ("{}", ""),
        (
            "{}",
            "data: {\"choices\":[{\"finish_reason\":\"tool_calls\"}]}\n\ndata: [DONE]\n\n",
        ),
    ] {
        let call =
            json!({"index":0, "id":"write", "function":{"name":"Write", "arguments":arguments}});
        let chunk = json!({"choices":[{"delta":{"tool_calls":[call]}}]});
        let filtered = json!({"choices":[{"finish_reason":"content_filter"}]});
        let transport = Arc::new(FakeTransport::with_response(FakeResponse {
            status: 200,
            request_id: None,
            chunks: vec![Ok(
                format!("data: {chunk}\n\ndata: {filtered}\n\n{tail}").into_bytes()
            )],
        }));
        let events = OpenAiModel::with_transport(config("test-model"), transport)
            .stream(request(), CancellationToken::new())
            .await
            .unwrap()
            .collect::<Vec<_>>()
            .await;
        let [Ok(ModelStreamEvent::ToolCallDelta { .. }), Ok(ModelStreamEvent::Interrupted { error, .. })] =
            events.as_slice()
        else {
            panic!("unexpected events: {events:?}");
        };
        assert!(error.is_terminal_provider_failure());
        assert_eq!(error.diagnostic().message(), Some("content_filter"));
    }
}

#[tokio::test]
async fn stream_preserves_tool_identity_when_followup_chunk_has_empty_fields() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(concat!(
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-valid\",\"function\":{\"name\":\"Bash\",\"arguments\":\"{\\\"command\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"\",\"function\":{\"name\":\"\",\"arguments\":\"\\\"pwd\\\"}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        )
        .as_bytes()
        .to_vec())],
    }));
    let model = OpenAiModel::with_transport(config("qwen3"), transport);
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<ModelResult<Vec<_>>>()
        .expect("valid events");

    let completed = events
        .into_iter()
        .find_map(|event| match event {
            ModelStreamEvent::Completed(response) => Some(response),
            _ => None,
        })
        .expect("completed event");
    let ModelMessage::Assistant { tool_calls, .. } = completed.message() else {
        panic!("assistant response required");
    };
    assert_eq!(tool_calls.len(), 1);
    assert_eq!(tool_calls[0].id(), "call-valid");
    assert_eq!(tool_calls[0].name(), "Bash");
    assert_eq!(tool_calls[0].arguments().as_map()["command"], "pwd");
}

#[tokio::test]
async fn stream_emits_standard_events_and_aggregates_interleaved_tools() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: Some("header-ignored".into()),
        chunks: vec![Ok(concat!(
            "data: {\"id\":\"chatcmpl-1\",\"choices\":[{\"delta\":{\"reasoning\":\"think \"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":1,\"id\":\"call-b\",\"function\":{\"name\":\"B\",\"arguments\":\"{\\\"b\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0,\"id\":\"call-a\",\"function\":{\"name\":\"A\",\"arguments\":\"{\\\"a\\\":\"}}]},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5,\"prompt_tokens_details\":{\"cached_tokens\":1}}}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"answer\",\"tool_calls\":[{\"index\":1,\"id\":\"\",\"function\":{\"name\":\"\",\"arguments\":\"2}\"}},{\"index\":0,\"id\":\"\",\"function\":{\"name\":\"\",\"arguments\":\"1}\"}}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        ).as_bytes().to_vec())],
    }));
    let model = OpenAiModel::with_transport(config("qwen3"), transport);
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await;
    let events = events
        .into_iter()
        .collect::<ModelResult<Vec<_>>>()
        .expect("valid events");

    assert!(events.iter().any(
        |event| matches!(event, ModelStreamEvent::ReasoningDelta { text } if text == "think ")
    ));
    assert!(events
        .iter()
        .any(|event| matches!(event, ModelStreamEvent::TextDelta { text } if text == "answer")));
    assert_eq!(
        events
            .iter()
            .filter(|event| matches!(event, ModelStreamEvent::ToolCallDelta { .. }))
            .count(),
        4
    );
    assert!(events.iter().any(|event| matches!(event, ModelStreamEvent::Usage(usage) if usage.input_tokens == 3 && usage.output_tokens == 5 && usage.cache_read_input_tokens == Some(1))));

    let completed = events
        .into_iter()
        .find_map(|event| match event {
            ModelStreamEvent::Completed(response) => Some(response),
            _ => None,
        })
        .expect("completed event");
    assert_eq!(completed.stop_reason(), &StopReason::ToolUse);
    assert_eq!(completed.request_id(), Some("chatcmpl-1"));
    assert_eq!(completed.assistant_text(), Some("answer".into()));
    assert_eq!(completed.usage().expect("usage").output_tokens, 5);
    let ModelMessage::Assistant {
        content,
        tool_calls,
    } = completed.message()
    else {
        panic!("assistant response required");
    };
    assert!(matches!(&content[0], ContentBlock::Reasoning { text, .. } if text == "think "));
    assert_eq!(tool_calls[0].id(), "call-a");
    assert_eq!(tool_calls[0].arguments().as_map()["a"], 1);
    assert_eq!(tool_calls[1].id(), "call-b");
    assert_eq!(tool_calls[1].arguments().as_map()["b"], 2);
}

/// [回归测试] 同一 Qwen adapter 的连续请求须各取自己的尾帧 usage，不能复用首轮计数。
#[tokio::test]
async fn test_qwen_usage_tracks_each_request_with_history() {
    let transport = Arc::new(FakeTransport::default());
    for (input, output, cached) in [(100, 7, 20), (500, 11, 60)] {
        let usage = json!({"prompt_tokens": input, "completion_tokens": output,
            "prompt_tokens_details": {"cached_tokens": cached}});
        transport.responses.lock().unwrap().push(FakeResponse {
            status: 200, request_id: None,
            chunks: vec![Ok(format!(
                "data: {{\"choices\":[{{\"delta\":{{\"content\":\"answer\"}},\"finish_reason\":\"stop\"}}]}}\n\ndata: {{\"choices\":[],\"usage\":{usage}}}\n\ndata: [DONE]\n\n"
            ).into_bytes())],
        });
    }
    let model = OpenAiModel::with_transport(config("qwen3"), transport.clone());
    let mut history = vec![ModelMessage::user_text("go")];
    for (input, output, cached) in [(100, 7, 20), (500, 11, 60)] {
        let response = model
            .complete(ModelRequest::new(history.clone()), CancellationToken::new())
            .await
            .unwrap();
        let usage = response.usage().unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.cache_read_input_tokens
            ),
            (input, output, Some(cached))
        );
        history.push(ModelMessage::user_text("full next-turn history"));
    }
    let bodies = transport.bodies();
    assert_eq!(bodies.len(), 2);
    assert_eq!(bodies[1]["messages"].as_array().unwrap().len(), 2);
    assert_eq!(bodies[1]["stream_options"]["include_usage"], true);
}

/// [回归测试] P1-4：无 choices 的帧只有携带 usage 时才是合法 usage-only 尾帧；
/// 其余（畸形空帧）必须上报解码诊断，不得静默降级为空事件。
#[tokio::test]
async fn stream_choice_less_frame_is_diagnosed_unless_it_carries_usage() {
    let malformed = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(
            b"data: {\"id\":\"chatcmpl-malformed\",\"object\":\"chat.completion.chunk\"}\n\ndata: [DONE]\n\n"
                .to_vec(),
        )],
    }));
    let events =
        OpenAiModel::with_transport(config_without_protocol_retry("gpt-4o"), malformed.clone())
            .stream(
                ModelRequest::new(vec![ModelMessage::user_text("go")]),
                CancellationToken::new(),
            )
            .await
            .expect("stream")
            .collect::<Vec<_>>()
            .await;

    assert_eq!(events.len(), 1, "畸形帧必须 fail closed：{events:?}");
    let Err(error) = &events[0] else {
        panic!("无 choices 且无 usage 的帧必须产生解码诊断：{events:?}");
    };
    let protocol = error.protocol_error().expect("provider protocol error");
    assert_eq!(protocol.kind(), crate::ProtocolErrorKind::Provider);
    assert_eq!(protocol.summary(), Some("openai_stream_missing_choices"));
    assert_eq!(malformed.bodies().len(), 1, "无可见输出时不得重放请求");

    let usage_only = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"answer\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":5}}\n\n",
            "data: [DONE]\n\n"
        )
        .as_bytes()
        .to_vec())],
    }));
    let events = OpenAiModel::with_transport(config_without_protocol_retry("qwen3"), usage_only)
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await;

    assert!(
        events.iter().all(ModelResult::is_ok),
        "合法 usage-only 尾帧不得报错：{events:?}"
    );
    assert!(events
        .iter()
        .any(|event| matches!(event, Ok(ModelStreamEvent::Usage(_)))));
    assert!(events
        .iter()
        .any(|event| matches!(event, Ok(ModelStreamEvent::Completed(_)))));
}

/// [回归测试] P1-4：`delta` 类型错须成为可见诊断，不能按 `Value::Null` 静默继续；
/// 已交付的正文仍保留，畸形帧以携带摘要的中断终止。
#[tokio::test]
async fn stream_delta_type_error_is_diagnosed_on_the_visible_surface() {
    let transport = Arc::new(FakeTransport::with_response(FakeResponse {
        status: 200,
        request_id: None,
        chunks: vec![Ok(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"partial\"},\"finish_reason\":null}]}\n\n",
            "data: {\"choices\":[{\"delta\":\"not-an-object\"}]}\n\n"
        )
        .as_bytes()
        .to_vec())],
    }));
    let model =
        OpenAiModel::with_transport(config_without_protocol_retry("gpt-4o"), transport.clone());
    let events = model
        .stream(
            ModelRequest::new(vec![ModelMessage::user_text("go")]),
            CancellationToken::new(),
        )
        .await
        .expect("stream")
        .collect::<Vec<_>>()
        .await;

    assert!(
        matches!(
            events.as_slice(),
            [
                Ok(ModelStreamEvent::TextDelta { text }),
                Ok(ModelStreamEvent::Interrupted {
                    attempts: 1,
                    max_attempts: 1,
                    ..
                }),
            ] if text == "partial"
        ),
        "已交付正文后遇畸形 delta 必须中断并携带诊断：{events:?}"
    );
    let Some(Ok(ModelStreamEvent::Interrupted { error, .. })) = events.last() else {
        panic!("interrupted event required");
    };
    let protocol = error.protocol_error().expect("provider protocol error");
    assert_eq!(protocol.kind(), crate::ProtocolErrorKind::Provider);
    assert_eq!(protocol.summary(), Some("openai_stream_delta_not_object"));
    assert!(events
        .iter()
        .all(|event| !matches!(event, Ok(ModelStreamEvent::Completed(_)))));
    assert_eq!(transport.bodies().len(), 1, "已产生正文的请求不得重放");
}

/// [回归测试] P1-4：tool call 的 `arguments`/`function` 类型错须成为解码诊断，
/// 残缺参数不得以残缺形式进入 `ToolCallDelta`，也不得进入 `Completed`。
#[tokio::test]
async fn stream_tool_arguments_type_error_is_diagnosed_without_partial_delta() {
    for (payload, expected_summary) in [
        (
            "{\"index\":0,\"id\":\"call-1\",\"function\":{\"name\":\"Bash\",\"arguments\":{\"command\":\"pwd\"}}}",
            "openai_stream_arguments_not_string",
        ),
        (
            "{\"index\":0,\"id\":\"call-1\",\"function\":\"Bash\"}",
            "openai_stream_function_not_object",
        ),
    ] {
        let transport = Arc::new(FakeTransport::with_response(FakeResponse {
            status: 200,
            request_id: None,
            chunks: vec![Ok(
                format!("data: {{\"choices\":[{{\"delta\":{{\"tool_calls\":[{payload}]}}}}]}}\n\ndata: [DONE]\n\n")
                    .into_bytes(),
            )],
        }));
        let model = OpenAiModel::with_transport(
            config_without_protocol_retry("gpt-4o"),
            transport.clone(),
        );
        let events = model
            .stream(
                ModelRequest::new(vec![ModelMessage::user_text("go")]),
                CancellationToken::new(),
            )
            .await
            .expect("stream")
            .collect::<Vec<_>>()
            .await;

        assert!(
            events
                .iter()
                .all(|event| !matches!(event, Ok(ModelStreamEvent::ToolCallDelta { .. }))),
            "残缺参数不得进入 ToolCallDelta：{events:?}"
        );
        assert_eq!(events.len(), 1, "畸形工具分片必须 fail closed：{events:?}");
        let Err(error) = &events[0] else {
            panic!("畸形工具分片必须产生解码诊断：{events:?}");
        };
        let protocol = error.protocol_error().expect("provider protocol error");
        assert_eq!(protocol.kind(), crate::ProtocolErrorKind::Provider);
        assert_eq!(
            protocol.summary(),
            Some(expected_summary),
            "类型错摘要必须可读：{protocol}"
        );
    }
}

/// [回归测试] 只读输出预算接口与 wire 解析同源（H6）。
#[test]
fn output_token_limit_matches_the_resolved_wire_budget() {
    let model = OpenAiModel::new(
        config("deepseek-r1")
            .with_max_tokens(4_096)
            .with_reasoning_effort("high"),
    );
    assert_eq!(model.output_token_limit(), Some(4_096));
    let body = request_functions::body_for_test(
        &model.config,
        &ModelRequest::new(vec![ModelMessage::user_text("summarize")]),
    );
    assert_eq!(body["max_tokens"], 4_096);
    assert_eq!(body["reasoning_effort"], "high");
}
