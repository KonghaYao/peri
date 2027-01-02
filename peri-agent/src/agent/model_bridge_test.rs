use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use futures::{stream, StreamExt};

use peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;
use peri_model::JsonObject;
use peri_model::Model;
use peri_model::ModelCapabilities;
use peri_model::ModelMessage;
use peri_model::ModelRequest;
use peri_model::ModelResponse;
use peri_model::ModelResult;
use peri_model::ModelStream;
use peri_model::ModelStreamEvent;
use peri_model::PreparedModelRequest;
use peri_model::StopReason;
use peri_model::TokenUsage;
use peri_model::ToolCall;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::agent::compact_v2::projection::ProviderCapabilities;
use crate::agent::compact_v2::projection::ProviderProtocol;
use crate::agent::events_v2::EventBus;
use crate::agent::events_v2::EventBusConfig;
use crate::agent::events_v2::RenderEvent;
use crate::agent::model_bridge::AgentModelBridge;
use crate::agent::react::ReactLLM;
use crate::agent::react::StreamingContext;
use crate::error::AgentError;
use crate::messages::BaseMessage;
use crate::messages::ContentBlock;
use crate::messages::MessageContent;
use peri_acp_types::identity::AgentId;
use peri_acp_types::identity::AttemptId;

#[test]
fn bridge_keeps_typed_model_error_context() {
    let error = crate::agent::model_bridge::map_model_error(peri_model::ModelError::http_status(
        429,
        "anthropic",
        Some("req_429"),
    ));

    match error {
        AgentError::ModelError(error) => {
            assert_eq!(error.http_status_code(), Some(429));
            assert_eq!(error.provider(), Some("anthropic"));
            assert_eq!(error.request_id(), Some("req_429"));
        }
        other => panic!("typed model error was flattened: {other:?}"),
    }
}

struct InterruptedModel(&'static str);

#[async_trait]
impl Model for InterruptedModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }
    async fn stream(
        &self,
        _request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        Ok(ModelStream::with_parent_cancellation(
            stream::iter(vec![
                Ok(ModelStreamEvent::ReasoningDelta {
                    text: "未签名思考".into(),
                }),
                Ok(ModelStreamEvent::TextDelta {
                    text: self.0.into(),
                }),
                Ok(ModelStreamEvent::TextDelta {
                    text: self.0.into(),
                }),
                Ok(ModelStreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("partial-tool".into()),
                    name: Some("Count".into()),
                    arguments_delta: "{".into(),
                }),
                Ok(ModelStreamEvent::Interrupted {
                    error: peri_model::ModelError::stream_interrupted(
                        Some("anthropic"),
                        Some("req-partial"),
                    ),
                    attempts: 2,
                    max_attempts: 4,
                }),
            ]),
            cancellation,
        ))
    }
}

/// [回归测试] 中断保留文本与消息身份，不回灌思考/半截工具，不重发文本。
#[tokio::test]
async fn test_bridge_stream_interruption_preserves_only_partial_text() {
    for text in ["部分正文", "  ", ""] {
        let bridge = AgentModelBridge::new(Arc::new(InterruptedModel(text)));
        let (bus, mut handles) = EventBus::new(EventBusConfig::default());
        let reasoning = bridge
            .generate_reasoning(
                &[BaseMessage::human("继续")],
                &[],
                Some(StreamingContext {
                    event_bus: Arc::new(bus),
                    attempt_id: AttemptId::new(),
                    agent_id: AgentId::new(),
                    cancel: CancellationToken::new(),
                    call_context: None,
                }),
            )
            .await
            .expect("the generate reasoning fixture result is required for this assertion");
        let expected = text.repeat(2);
        assert_eq!(reasoning.thought, expected);
        assert!(reasoning.tool_calls.is_empty());
        assert!(reasoning.usage.is_none());
        assert!(reasoning.streamed);
        let interruption = reasoning
            .stream_interruption
            .expect("the stream interruption fixture result is required for this assertion");
        assert_eq!((interruption.attempts, interruption.max_attempts), (2, 4));
        assert_eq!(interruption.error.request_id(), Some("req-partial"));
        let mut chunks = Vec::new();
        let mut started = Vec::new();
        let mut ended = Vec::new();
        while let Ok(event) = handles.render_rx.try_recv() {
            match event {
                RenderEvent::TextChunk {
                    message_id, chunk, ..
                } => chunks.push((message_id, chunk)),
                RenderEvent::ToolStarted {
                    tool_call_id, name, ..
                } => started.push((tool_call_id, name)),
                RenderEvent::ToolEnded {
                    tool_call_id,
                    name,
                    is_error,
                    ..
                } => ended.push((tool_call_id, name, is_error)),
                _ => {}
            }
        }
        assert_eq!(
            chunks
                .iter()
                .map(|(_, chunk)| chunk.clone())
                .collect::<Vec<_>>(),
            vec![text, text],
            "只允许原始增量，不可重放"
        );
        // 首个带 id/name 的 ToolCallDelta 已提前 emit ToolStarted：中断后走续跑、
        // 不重放该块，缺配对 ToolEnded 会让 TUI 永久停在"进行中"。
        assert_eq!(
            started,
            vec![("partial-tool".to_string(), "Count".to_string())],
            "半截工具调用应在首个 delta 提前登记"
        );
        assert_eq!(
            ended,
            vec![("partial-tool".to_string(), "Count".to_string(), true)],
            "中断须为已 emit 的 ToolStarted 补配对 error ToolEnded"
        );
        assert!(
            chunks.windows(2).all(|pair| pair[0].0 == pair[1].0),
            "流式 chunk 必须共享同一 message_id"
        );
        match reasoning.source_message {
            Some(source) => {
                assert!(!expected.is_empty(), "空正文不得制造 assistant 消息");
                assert_eq!(reasoning.final_answer.as_deref(), Some(expected.as_str()));
                assert!(
                    chunks
                        .iter()
                        .all(|(message_id, _)| *message_id == source.id()),
                    "chunk 身份须与定型消息对齐"
                );
                assert_eq!(source.content(), expected);
                assert!(
                    matches!(&source, BaseMessage::Ai { content: MessageContent::Text(text), tool_calls, .. } if text == &expected && tool_calls.is_empty())
                );
            }
            None => {
                // 纯空白是非空内容（`MessageContent::is_empty` 不 trim），只有真空正文
                // 才走该分支：不伪造 assistant 消息，避免下一轮请求出现空 text block。
                assert_eq!(expected, "", "只有空正文可以不产生 source_message");
                assert!(
                    reasoning.final_answer.is_none(),
                    "无正文中断不能伪造最终回答"
                );
            }
        }
    }
}

struct FakeModel;

struct CaptureSystemModel {
    streamed_requests: Arc<Mutex<Vec<ModelRequest>>>,
}

#[tokio::test]
async fn over_window_final_reason_fails_explicitly_with_a_single_dynamic_prompt_read() {
    use crate::agent::stages::{reason::run_reason, ReasonInput, StageContext};
    use crate::agent::token::ContextBudget;
    use crate::session::store::FrozenContext;
    use crate::session::Session;

    let requests = Arc::new(Mutex::new(Vec::new()));
    let calls = Arc::new(AtomicUsize::new(0));
    let reads = calls.clone();
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: requests.clone(),
    }))
    .with_system("base")
    .with_system_contribution_provider(Arc::new(move || {
        Ok(match reads.fetch_add(1, Ordering::SeqCst) {
            0 => "x".repeat(8_000),
            1 => "short suffix".into(),
            _ => panic!("duplicate contribution read"),
        })
    }));

    for attempt in 0..2 {
        let session = Session::new(Arc::from("/tmp"), FrozenContext::builder().build(), None);
        session
            .transcript()
            .write()
            .append(BaseMessage::human("hi"));
        let ctx = StageContext::builder(
            session.start_attempt(),
            session.transcript(),
            session.queue().clone(),
        )
        .with_llm(Arc::new(bridge.clone()))
        .with_context_budget(ContextBudget::new(1_000))
        .build();
        let result = run_reason(ReasonInput {
            context: ctx,
            has_tool_calls: false,
        })
        .await;
        if attempt == 0 {
            assert!(
                matches!(result, Err(AgentError::CompactBudgetUnrecovered { .. })),
                "over-window request must not be forwarded to the provider: {result:?}"
            );
            assert_eq!(calls.load(Ordering::SeqCst), 1);
            assert!(requests.lock().unwrap().is_empty());
            continue;
        }
        result.unwrap();
        assert_eq!(calls.load(Ordering::SeqCst), 2);
        let sent = requests.lock().unwrap();
        assert_eq!(sent.len(), 1);
        let system = sent[0].messages[0].text_content().unwrap();
        assert_eq!(
            system,
            format!("base{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\n\nshort suffix")
        );
    }
}

/// [回归测试] 压力估算包含 frozen system，却不得再次读取动态贡献或构造请求。
#[test]
fn test_bridge_pressure_estimate_is_pure_and_includes_frozen_system() {
    let streamed_requests = Arc::new(Mutex::new(Vec::new()));
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let calls = provider_calls.clone();
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: streamed_requests.clone(),
    }))
    .with_system("base".repeat(90_000))
    .with_system_contribution_provider(Arc::new(move || {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok("dynamic".into())
    }));
    let messages = [BaseMessage::human("more".repeat(6_000))];
    assert_eq!(bridge.estimate_request_tokens(&messages, &[]), 96_000);
    assert_eq!(bridge.estimate_request_tokens(&messages, &[]), 96_000);
    assert_eq!(provider_calls.load(Ordering::SeqCst), 0);
    assert!(streamed_requests
        .lock()
        .expect("streamed requests lock mutex must remain unpoisoned throughout the test")
        .is_empty());
}

#[async_trait]
impl Model for CaptureSystemModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            supports_streaming: true,
            ..ModelCapabilities::default()
        }
    }

    fn prepare_request(&self, _request: &ModelRequest) -> ModelResult<PreparedModelRequest> {
        PreparedModelRequest::observe(
            peri_model::ProviderProtocol::Other {
                value: "capture".into(),
            },
            "capture-model",
            url::Url::parse("https://example.invalid").expect("valid URL"),
            serde_json::json!({}),
            std::collections::BTreeMap::new(),
        )
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        self.streamed_requests
            .lock()
            .expect("self streamed requests mutex must remain unpoisoned throughout the test")
            .push(request);
        let response = ModelResponse::try_new(
            ModelMessage::assistant_text("done"),
            StopReason::EndTurn,
            None,
            None,
        )?;
        Ok(ModelStream::with_parent_cancellation(
            stream::iter(vec![Ok(ModelStreamEvent::Completed(response))]),
            cancellation,
        ))
    }
}

/// [回归测试] dynamic system contribution 必须在每个真实模型请求构造时读取，
/// 且 observed-body 路径与 stream 复用同一 request，不能重复读取或累加旧后缀。
#[tokio::test]
async fn test_bridge_dynamic_system_contribution_reads_current_value_once_per_request() {
    let streamed_requests = Arc::new(Mutex::new(Vec::new()));
    let dynamic = Arc::new(Mutex::new("DYNAMIC_ONE".to_string()));
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let provider = {
        let dynamic = Arc::clone(&dynamic);
        let provider_calls = Arc::clone(&provider_calls);
        Arc::new(move || {
            provider_calls.fetch_add(1, Ordering::SeqCst);
            Ok(dynamic
                .lock()
                .expect("dynamic lock mutex must remain unpoisoned throughout the test")
                .clone())
        })
    };
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: Arc::clone(&streamed_requests),
    }))
    .with_system("BASE")
    .with_system_contribution_provider(provider);

    bridge
        .generate_reasoning_with_observed_body(&[BaseMessage::human("one")], &[], None)
        .await
        .expect("the generate reasoning with observed body fixture result is required for this assertion");
    *dynamic
        .lock()
        .expect("dynamic lock mutex must remain unpoisoned throughout the test") =
        "DYNAMIC_TWO".to_string();
    bridge
        .generate_reasoning_with_observed_body(&[BaseMessage::human("two")], &[], None)
        .await
        .expect("the generate reasoning with observed body fixture result is required for this assertion");

    let requests = streamed_requests
        .lock()
        .expect("streamed requests lock mutex must remain unpoisoned throughout the test");
    assert_eq!(requests.len(), 2);
    let systems: Vec<_> = requests
        .iter()
        .map(|request| {
            request.messages[0]
                .text_content()
                .expect("首条必须是 system message")
        })
        .collect();
    assert_eq!(
        systems,
        [
            format!("BASE{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\n\nDYNAMIC_ONE"),
            format!("BASE{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\n\nDYNAMIC_TWO"),
        ]
    );
    assert_eq!(systems[0].matches("BASE").count(), 1);
    assert_eq!(systems[0].matches("DYNAMIC_ONE").count(), 1);
    assert!(!systems[0].contains("DYNAMIC_TWO"));
    assert_eq!(systems[1].matches("BASE").count(), 1);
    assert_eq!(systems[1].matches("DYNAMIC_TWO").count(), 1);
    assert!(!systems[1].contains("DYNAMIC_ONE"));
    assert_eq!(provider_calls.load(Ordering::SeqCst), 2);
    assert_eq!(
        systems
            .iter()
            .map(|system| peri_model::prompt_cache::strip_system_prompt_dynamic_boundaries(system))
            .collect::<Vec<_>>(),
        ["BASE\n\nDYNAMIC_ONE", "BASE\n\nDYNAMIC_TWO"]
    );
}

#[tokio::test]
async fn test_bridge_dynamic_contribution_preserves_explicit_seam_for_empty_and_absent_base() {
    for (base, expected, expected_wire) in [
        (
            Some(""),
            format!("{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}\n\nDYNAMIC"),
            "\n\nDYNAMIC",
        ),
        (
            None,
            format!("{SYSTEM_PROMPT_DYNAMIC_BOUNDARY}DYNAMIC"),
            "DYNAMIC",
        ),
    ] {
        let streamed_requests = Arc::new(Mutex::new(Vec::new()));
        let mut bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
            streamed_requests: Arc::clone(&streamed_requests),
        }));
        if let Some(base) = base {
            bridge = bridge.with_system(base);
        }
        bridge = bridge.with_system_contribution_provider(Arc::new(|| Ok("DYNAMIC".to_string())));

        bridge
            .generate_reasoning(&[BaseMessage::human("hello")], &[], None)
            .await
            .expect("the generate reasoning fixture result is required for this assertion");

        let requests = streamed_requests
            .lock()
            .expect("streamed requests lock mutex must remain unpoisoned throughout the test");
        let system = requests[0].messages[0]
            .text_content()
            .expect("dynamic contribution must produce a system message");
        assert_eq!(system, expected);
        assert_eq!(
            peri_model::prompt_cache::strip_system_prompt_dynamic_boundaries(&system),
            expected_wire
        );
    }
}

#[tokio::test]
async fn test_bridge_without_contribution_provider_preserves_base_system() {
    let streamed_requests = Arc::new(Mutex::new(Vec::new()));
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: Arc::clone(&streamed_requests),
    }))
    .with_system("BASE");

    bridge
        .generate_reasoning(&[BaseMessage::human("hello")], &[], None)
        .await
        .expect("the generate reasoning fixture result is required for this assertion");

    let requests = streamed_requests
        .lock()
        .expect("streamed requests lock mutex must remain unpoisoned throughout the test");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].messages[0]
            .text_content()
            .expect("首条必须是 system message"),
        "BASE"
    );
}

#[tokio::test]
async fn test_bridge_empty_dynamic_contribution_preserves_base_system() {
    let streamed_requests = Arc::new(Mutex::new(Vec::new()));
    let provider_calls = Arc::new(AtomicUsize::new(0));
    let provider = {
        let provider_calls = Arc::clone(&provider_calls);
        Arc::new(move || {
            provider_calls.fetch_add(1, Ordering::SeqCst);
            Ok(String::new())
        })
    };
    let bridge = AgentModelBridge::from_arc(Arc::new(CaptureSystemModel {
        streamed_requests: Arc::clone(&streamed_requests),
    }))
    .with_system("BASE")
    .with_system_contribution_provider(provider);

    bridge
        .generate_reasoning(&[BaseMessage::human("hello")], &[], None)
        .await
        .expect("the generate reasoning fixture result is required for this assertion");

    let requests = streamed_requests
        .lock()
        .expect("streamed requests lock mutex must remain unpoisoned throughout the test");
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].messages[0]
            .text_content()
            .expect("首条必须是 system message"),
        "BASE"
    );
    assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
}

#[path = "model_bridge_external_test.rs"]
mod external_tests;

#[async_trait]
impl Model for FakeModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            supports_tools: true,
            supports_reasoning: true,
            supports_vision: false,
            supports_streaming: true,
        }
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        let response = ModelResponse::try_new(
            ModelMessage::assistant(
                vec![
                    peri_model::ContentBlock::Reasoning {
                        text: "think".into(),
                        signature: Some("signature".into()),
                    },
                    peri_model::ContentBlock::text("answer"),
                ],
                vec![ToolCall::new(
                    "call_1",
                    "shell",
                    JsonObject::from_value(json!({"command": "pwd"}))
                        .expect("from_value must accept this test fixture representation"),
                )],
            ),
            StopReason::ToolUse,
            Some(TokenUsage::new(3, 5)),
            Some("request_1".into()),
        )?;
        Ok(ModelStream::with_parent_cancellation(
            stream::iter(vec![
                Ok(ModelStreamEvent::TextDelta {
                    text: "answer".into(),
                }),
                Ok(ModelStreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".into()),
                    name: Some("shell".into()),
                    arguments_delta: r#"{"command":"pwd"}"#.into(),
                }),
                Ok(ModelStreamEvent::Usage(TokenUsage::new(3, 5))),
                Ok(ModelStreamEvent::Completed(response)),
            ]),
            cancellation,
        ))
    }
}

struct EmptyStreamModel;

#[async_trait]
impl Model for EmptyStreamModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            supports_streaming: true,
            ..ModelCapabilities::default()
        }
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        Ok(ModelStream::with_parent_cancellation(
            stream::empty::<ModelResult<ModelStreamEvent>>(),
            cancellation,
        ))
    }
}

#[tokio::test]
async fn bridge_maps_empty_stream_to_typed_protocol_error() {
    let bridge = AgentModelBridge::from_arc(Arc::new(EmptyStreamModel));
    let result = bridge
        .generate_reasoning(&[BaseMessage::human("hello")], &[], None)
        .await;

    match result {
        Err(AgentError::ModelError(error)) => {
            assert_eq!(
                error.protocol_error().map(|protocol| protocol.kind()),
                Some(peri_model::ProtocolErrorKind::StreamEndedWithoutCompleted)
            );
        }
        other => panic!("empty stream lost typed protocol error: {other:?}"),
    }
}

#[tokio::test]
async fn bridge_preserves_completed_message_and_only_emits_visible_deltas() {
    let bridge = AgentModelBridge::from_arc(Arc::new(FakeModel));
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let streaming = StreamingContext {
        event_bus: Arc::new(bus),
        attempt_id: AttemptId::new(),
        agent_id: AgentId::new(),
        cancel: CancellationToken::new(),
        call_context: None,
    };

    let reasoning = bridge
        .generate_reasoning(&[BaseMessage::human("hello")], &[], Some(streaming))
        .await
        .expect("the generate reasoning fixture result is required for this assertion");

    assert_eq!(reasoning.final_answer.as_deref(), Some("answer"));
    assert_eq!(reasoning.thought, "think");
    assert_eq!(reasoning.tool_calls.len(), 1);
    assert_eq!(reasoning.tool_calls[0].id, "call_1");
    assert_eq!(reasoning.tool_calls[0].name, "shell");
    assert_eq!(reasoning.tool_calls[0].input, json!({"command": "pwd"}));
    assert_eq!(
        reasoning
            .usage
            .expect("the usage fixture result is required for this assertion")
            .input_tokens,
        3
    );
    assert_eq!(reasoning.stop_reason, StopReason::ToolUse);

    // v2 直发（v1 ExecutorEvent 流式中间态已退役）：TextDelta → RenderEvent::TextChunk
    let first = handles
        .render_rx
        .try_recv()
        .expect("应收到 RenderEvent::TextChunk");
    assert!(matches!(
        first,
        RenderEvent::TextChunk { chunk, .. } if chunk == "answer"
    ));
    // [Fix think-end] 首个带 id/name 的 ToolCallDelta 提前 emit ToolStarted
    //（input=Null——参数尚未流式生成，由 dispatch 的正式 ToolStarted 经
    // TUI start_tool 重复 id upsert 填充）
    let started = handles
        .render_rx
        .try_recv()
        .expect("应收到提前的 RenderEvent::ToolStarted");
    assert!(matches!(
        started,
        RenderEvent::ToolStarted {
            tool_call_id,
            name,
            input,
            ..
        } if tool_call_id == "call_1" && name == "shell" && input == serde_json::Value::Null
    ));
    // Usage / Completed 不产生额外 Render 事件
    assert!(
        handles.render_rx.try_recv().is_err(),
        "不应有额外 Render 事件"
    );
}

/// 纯「思考 → 工具」（无正文）模型流：验证 thinking 结束后首个带 id/name 的
/// ToolCallDelta 提前 emit ToolStarted（input=Null），且后续 delta 幂等不再发。
struct ThinkingToolModel(StopReason);

#[async_trait]
impl Model for ThinkingToolModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            supports_tools: true,
            supports_reasoning: true,
            supports_vision: false,
            supports_streaming: true,
        }
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        let response = ModelResponse::try_new(
            ModelMessage::assistant(
                vec![peri_model::ContentBlock::Reasoning {
                    text: "think".into(),
                    signature: None,
                }],
                vec![ToolCall::new(
                    "call_1",
                    "shell",
                    JsonObject::from_value(json!({"command": "pwd"}))
                        .expect("from_value must accept this test fixture representation"),
                )],
            ),
            self.0.clone(),
            Some(TokenUsage::new(3, 5)),
            Some("request_1".into()),
        )?;
        Ok(ModelStream::with_parent_cancellation(
            stream::iter(vec![
                // Only the following summary may reach the thought renderer.
                Ok(ModelStreamEvent::RawReasoningDelta {
                    output_index: 0,
                    item_id: Some("r".into()),
                    content_index: 0,
                    text: "source-only".into(),
                }),
                Ok(ModelStreamEvent::ReasoningDelta {
                    text: "think".into(),
                }),
                Ok(ModelStreamEvent::ToolCallDelta {
                    index: 0,
                    id: Some("call_1".into()),
                    name: Some("shell".into()),
                    arguments_delta: r#"{"command":"pwd"}"#.into(),
                }),
                // 后续参数 delta 无 id/name：不应重复发 ToolStarted
                Ok(ModelStreamEvent::ToolCallDelta {
                    index: 0,
                    id: None,
                    name: None,
                    arguments_delta: String::new(),
                }),
                Ok(ModelStreamEvent::Usage(TokenUsage::new(3, 5))),
                Ok(ModelStreamEvent::Completed(response)),
            ]),
            cancellation,
        ))
    }
}

#[tokio::test]
async fn bridge_emits_tool_started_on_first_tool_call_delta() {
    // [Fix think-end] 思考完直接调工具（无正文）：首个带 id/name 的
    // ToolCallDelta 到达即提前发 ToolStarted（工具块开始 = 推理结束），
    // TUI 收到后立即冻结推理动画，不再空转到 dispatch_tools 的正式
    // ToolStarted（模型流结束后才发出）。
    let bridge = AgentModelBridge::from_arc(Arc::new(ThinkingToolModel(StopReason::ToolUse)));
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let streaming = StreamingContext {
        event_bus: Arc::new(bus),
        attempt_id: AttemptId::new(),
        agent_id: AgentId::new(),
        cancel: CancellationToken::new(),
        call_context: None,
    };

    let reasoning = bridge
        .generate_reasoning(&[BaseMessage::human("hello")], &[], Some(streaming))
        .await
        .expect("the generate reasoning fixture result is required for this assertion");
    assert_eq!(reasoning.thought, "think");
    assert_eq!(reasoning.tool_calls.len(), 1);
    assert_eq!(reasoning.tool_calls[0].id, "call_1");

    // 事件序：ThinkingChunk → ToolStarted（提前，input=Null）→ 无更多 Render
    let first = handles
        .render_rx
        .try_recv()
        .expect("应收到 RenderEvent::ThinkingChunk");
    let chunk_message_id = match first {
        RenderEvent::ThinkingChunk {
            chunk, message_id, ..
        } => {
            assert_eq!(chunk, "think");
            message_id
        }
        other => panic!("第 1 个应为 ThinkingChunk，实际：{other:?}"),
    };
    let started = handles
        .render_rx
        .try_recv()
        .expect("应收到提前的 RenderEvent::ToolStarted");
    match started {
        RenderEvent::ToolStarted {
            tool_call_id,
            name,
            input,
            origin_message_id,
            origin_readable,
            ..
        } => {
            assert_eq!(tool_call_id, "call_1");
            assert_eq!(name, "shell");
            assert_eq!(input, serde_json::Value::Null);
            assert_eq!(
                origin_message_id,
                Some(chunk_message_id),
                "提前的工具事件必须携带真实 assistant 消息身份（纯工具轮次的唯一归属来源）"
            );
            assert_eq!(
                origin_readable,
                Some(true),
                "模型批次提前发射的 origin 是本次调用的持久消息，必须标记可回读"
            );
        }
        other => panic!("第 2 个应为 ToolStarted，实际：{other:?}"),
    }
    assert_eq!(
        reasoning
            .source_message
            .as_ref()
            .map(|message| message.id()),
        Some(chunk_message_id),
        "流式 chunk 与最终 assistant 消息必须是同一身份"
    );
    // 第二个 ToolCallDelta（无 id/name）幂等：不再发；Usage/Completed 无 Render
    assert!(
        handles.render_rx.try_recv().is_err(),
        "不应有额外 Render 事件"
    );
}

#[tokio::test]
async fn bridge_closes_tool_preview_on_filtered_response() {
    let bridge = AgentModelBridge::from_arc(Arc::new(ThinkingToolModel(StopReason::Other {
        value: "content_filter".into(),
    })));
    let (bus, mut handles) = EventBus::new(EventBusConfig::default());
    let streaming = StreamingContext {
        event_bus: Arc::new(bus),
        attempt_id: AttemptId::new(),
        agent_id: AgentId::new(),
        cancel: CancellationToken::new(),
        call_context: None,
    };
    let result = bridge
        .generate_reasoning(&[BaseMessage::human("hello")], &[], Some(streaming))
        .await;
    assert!(
        matches!(result, Err(AgentError::ModelError(error)) if error.is_terminal_provider_failure())
    );
    let events = std::iter::from_fn(|| handles.render_rx.try_recv().ok()).collect::<Vec<_>>();
    assert!(matches!(events.as_slice(), [
        RenderEvent::ThinkingChunk { .. },
        RenderEvent::ToolStarted { tool_call_id: start, .. },
        RenderEvent::ToolEnded { tool_call_id: end, is_error: true, .. }
    ] if start == "call_1" && start == end));
}

#[test]
fn provider_capabilities_are_mapped_conservatively() {
    let bridge = AgentModelBridge::from_arc(Arc::new(FakeModel));
    assert_eq!(
        bridge.provider_capabilities(),
        ProviderCapabilities {
            protocol: ProviderProtocol::Generic,
            signed_reasoning_must_be_whole: false,
        }
    );
}

/// 上报 Anthropic 协议的模型：验证 provider_capabilities 忠实映射协议身份。
///
/// FakeModel 未覆盖 `prepare_request`（默认返回 Err → 保守回退 Generic）；
/// 此模型覆盖它，证明协议身份来自 prepared request 投影，而不是一律硬编码。
struct AnthropicProtocolModel;

#[async_trait]
impl Model for AnthropicProtocolModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    fn prepare_request(&self, _request: &ModelRequest) -> ModelResult<PreparedModelRequest> {
        PreparedModelRequest::observe(
            peri_model::ProviderProtocol::Anthropic,
            "claude-test",
            url::Url::parse("https://api.anthropic.com").expect("valid URL"),
            serde_json::json!({}),
            std::collections::BTreeMap::new(),
        )
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        Ok(ModelStream::with_parent_cancellation(
            stream::pending::<ModelResult<ModelStreamEvent>>(),
            cancellation,
        ))
    }
}

#[test]
fn provider_capabilities_map_anthropic_protocol_faithfully() {
    let bridge = AgentModelBridge::from_arc(Arc::new(AnthropicProtocolModel));
    assert_eq!(
        bridge.provider_capabilities(),
        ProviderCapabilities {
            protocol: ProviderProtocol::Anthropic,
            signed_reasoning_must_be_whole: true,
        }
    );
}

#[test]
fn redacted_reasoning_roundtrips_through_agent_content() {
    let message = ModelMessage::assistant(
        vec![peri_model::ContentBlock::RedactedReasoning {
            data: Some("opaque-reasoning".into()),
        }],
        Vec::new(),
    );

    let agent_message = crate::agent::model_bridge::convert_model_message(&message)
        .expect("model content converts to Agent");
    let roundtrip = AgentModelBridge::convert_message(&agent_message)
        .expect("Agent must preserve standard redacted reasoning");

    assert_eq!(roundtrip, message);
}

#[test]
fn unknown_agent_content_fails_closed() {
    let error =
        AgentModelBridge::convert_message(&BaseMessage::human(MessageContent::Blocks(vec![
            ContentBlock::Unknown(json!({"type": "provider_only"})),
        ])))
        .unwrap_err();
    assert!(error.to_string().contains("unsupported agent content"));
}

#[test]
fn stop_reason_display_matches_legacy_wire_format() {
    assert_eq!(
        crate::agent::model_bridge::stop_reason_display(&StopReason::EndTurn),
        "end_turn"
    );
    assert_eq!(
        crate::agent::model_bridge::stop_reason_display(&StopReason::ToolUse),
        "tool_use"
    );
    assert_eq!(
        crate::agent::model_bridge::stop_reason_display(&StopReason::MaxTokens),
        "max_tokens"
    );
    assert_eq!(
        crate::agent::model_bridge::stop_reason_display(&StopReason::Continue),
        "continue"
    );
    assert_eq!(
        crate::agent::model_bridge::stop_reason_display(&StopReason::Other {
            value: "custom".into()
        }),
        "custom"
    );
}
#[path = "model_bridge_frozen_refresh_test.rs"]
mod frozen_refresh_tests;

include!("model_bridge_cancellation_cases.rs");
