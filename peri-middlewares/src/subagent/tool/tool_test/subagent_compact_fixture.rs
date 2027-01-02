//! 子代理自动压缩回归：生产装配链路继承主会话 compact 策略。
//!
//! 覆盖 spawn / resume / fork / 嵌套配置传播与子事件经 forwarder 到达 bridge。

use super::super::SubAgentTool;
use super::HostFixture;
use super::RecordingBridge;
use peri_acp_types::compact::CompactConfig;
use peri_acp_types::event_v2::ObserveEvent;
use peri_agent::messages::{BaseMessage, ToolCallRequest};
use peri_agent::tools::{BaseTool, ContextRetention, ToolContext};
use peri_model::{
    ContentBlock, Model, ModelCapabilities, ModelMessage, ModelRequest, ModelResponse, ModelResult,
    ModelStream, ModelStreamEvent, StopReason,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

// 65% 默认阈值下，固定前缀（system+工具定义）约 1.9k，单条结果约 0.78k；
// 窗口取 10000 使 8 条结果只触发一次比例压缩，且压缩后所有请求都低于阈值。
pub(super) const WORK_WINDOW: u32 = 10_000;

pub(super) fn write_agent_def(dir: &std::path::Path, name: &str) {
    let agents_dir = dir.join(".claude").join("agents");
    std::fs::create_dir_all(&agents_dir).unwrap();
    std::fs::write(
        agents_dir.join(format!("{name}.md")),
        format!(
            "---\nname: {name}\ndescription: compact regression agent\n---\n\nCompact regression agent.\n"
        ),
    )
    .unwrap();
}

/// 脚本化子模型：前 `tool_calls` 次请求调用 Work 工具，之后给出最终答案。
#[derive(Clone)]
pub(super) struct ScriptedCompactModel {
    state: Arc<ModelState>,
}

struct ModelState {
    window: Option<u32>,
    tool_calls: usize,
    calls: AtomicUsize,
    requests: Mutex<Vec<ModelRequest>>,
}

impl ScriptedCompactModel {
    pub(super) fn new(window: Option<u32>, tool_calls: usize) -> Self {
        Self {
            state: Arc::new(ModelState {
                window,
                tool_calls,
                calls: AtomicUsize::new(0),
                requests: Mutex::new(Vec::new()),
            }),
        }
    }

    pub(super) fn requests(&self) -> Vec<ModelRequest> {
        self.state.requests.lock().unwrap().clone()
    }

    fn respond(&self, request: &ModelRequest) -> Vec<ModelResult<ModelStreamEvent>> {
        let call = self.state.calls.fetch_add(1, Ordering::SeqCst);
        self.state.requests.lock().unwrap().push(request.clone());
        if call < self.state.tool_calls {
            crate::subagent::test_support::tool_events(vec![ToolCallRequest::new(
                format!("scripted-call-{call}"),
                "Work",
                serde_json::json!({}),
            )])
        } else {
            crate::subagent::test_support::text_events("compact-run-done")
        }
    }
}

#[async_trait::async_trait]
impl Model for ScriptedCompactModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities {
            supports_streaming: true,
            supports_tools: true,
            ..ModelCapabilities::default()
        }
    }

    fn context_window(&self) -> Option<u32> {
        self.state.window
    }

    fn prepare_stream(&self, request: ModelRequest) -> ModelResult<peri_model::PreparedModelCall> {
        let this = self.clone();
        let checkpoint = serde_json::json!({
            "provider": "fixture-scripted",
            "model": "scripted-compact",
            "endpoint": "https://fixture.invalid/messages",
            "credentialRef": "fixture:no-credentials",
            "body": &request,
        });
        Ok(peri_model::PreparedModelCall::new(
            checkpoint,
            move |cancellation| {
                let events = this.respond(&request);
                Ok(ModelStream::with_parent_cancellation(
                    futures::stream::iter(events),
                    cancellation,
                ))
            },
        ))
    }

    async fn stream(
        &self,
        request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        let events = self.respond(&request);
        Ok(ModelStream::with_parent_cancellation(
            futures::stream::iter(events),
            cancellation,
        ))
    }
}

/// 假摘要模型：返回可识别的 `<summary>` 文本。
pub(super) struct SummaryModel {
    calls: AtomicUsize,
}

impl SummaryModel {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
        })
    }

    pub(super) fn call_count(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

#[async_trait::async_trait]
impl Model for SummaryModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        unreachable!("摘要模型使用 complete")
    }

    async fn complete(
        &self,
        _request: ModelRequest,
        cancellation: CancellationToken,
    ) -> ModelResult<ModelResponse> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if cancellation.is_cancelled() {
            return Err(peri_model::ModelError::cancelled());
        }
        ModelResponse::try_new(
            ModelMessage::assistant_text(
                "<summary>COMPACT_SUMMARY: earlier work summarized.</summary>",
            ),
            StopReason::EndTurn,
            None,
            None,
        )
    }
}

struct WorkTool {
    results: Arc<AtomicUsize>,
}

#[async_trait::async_trait]
impl BaseTool for WorkTool {
    fn name(&self) -> &str {
        "Work"
    }

    fn description(&self) -> &str {
        "Record one large work result"
    }

    fn parameters(&self) -> serde_json::Value {
        serde_json::json!({"type": "object", "properties": {}})
    }

    fn is_direct(&self) -> bool {
        true
    }

    fn context_retention(&self) -> ContextRetention {
        ContextRetention::Recomputable
    }

    async fn invoke(
        &self,
        _input: serde_json::Value,
        _ctx: ToolContext<'_>,
    ) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
        let index = self.results.fetch_add(1, Ordering::SeqCst);
        Ok(format!("RESULT-{index} {}", "x".repeat(3_100)))
    }
}

pub(super) async fn compact_host(
    dir: &std::path::Path,
    label: &str,
    window: u32,
    summary: Arc<dyn Model>,
    bridge: Arc<RecordingBridge>,
) -> HostFixture {
    HostFixture::open_in_with_host(dir, label, move |host| {
        host.compact_config = Some(CompactConfig::default());
        host.context_window = Some(window);
        host.compact_llm = Some(summary);
        host.langfuse_bridge = Some(bridge as Arc<dyn peri_agent::agent::LangfuseBridgeLike>);
    })
    .await
}

pub(super) fn compact_tool(
    cwd: &str,
    model: &ScriptedCompactModel,
    results: Arc<AtomicUsize>,
) -> SubAgentTool {
    let parent_tools: Vec<Arc<dyn BaseTool>> = vec![Arc::new(WorkTool { results })];
    let model = Arc::new(model.clone()) as Arc<dyn Model>;
    SubAgentTool::new(
        Arc::new(parent_tools),
        None,
        Arc::new(move |_: Option<&str>| {
            crate::subagent::test_support::fixture_source(Arc::clone(&model), "scripted-compact")
        }),
        cwd.to_string(),
    )
    .with_system_builder(Arc::new(|_, _, _, _| "compact-child-identity".into()))
}

fn text_of(blocks: &[ContentBlock]) -> String {
    blocks
        .iter()
        .filter_map(|block| match block {
            ContentBlock::Text { text } => Some(text.as_str()),
            _ => None,
        })
        .collect()
}

fn request_text(request: &ModelRequest) -> String {
    request
        .messages
        .iter()
        .map(|message| match message {
            ModelMessage::System { content } | ModelMessage::User { content } => text_of(content),
            ModelMessage::Assistant { content, .. } => text_of(content),
            ModelMessage::ToolResult { result } => text_of(&result.content),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// 与 `peri-agent::agent::token::estimate_request_tokens` 同口径的近似估算。
fn request_estimate(request: &ModelRequest) -> u64 {
    let mut chars = 0usize;
    for message in &request.messages {
        match message {
            ModelMessage::System { content } | ModelMessage::User { content } => {
                chars += text_of(content).chars().count();
            }
            ModelMessage::Assistant {
                content,
                tool_calls,
            } => {
                chars += text_of(content).chars().count();
                for call in tool_calls {
                    chars += call.name().chars().count();
                    chars += serde_json::to_string(call.arguments())
                        .unwrap_or_default()
                        .chars()
                        .count();
                }
            }
            ModelMessage::ToolResult { result } => {
                chars += text_of(&result.content).chars().count();
            }
        }
    }
    for tool in &request.tools {
        chars += tool.name.chars().count();
        chars += tool.description.as_deref().unwrap_or("").chars().count();
        chars += serde_json::to_string(&tool.input_schema)
            .unwrap_or_default()
            .chars()
            .count();
    }
    (chars as u64).div_ceil(4)
}

fn threshold_tokens(config: &CompactConfig, window: u32) -> u64 {
    (f64::from(window) * config.async_compact_threshold).ceil() as u64
}

pub(super) async fn wait_for_compact_events(
    bridge: &Arc<RecordingBridge>,
    timeout: Duration,
) -> Vec<ObserveEvent> {
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let events = bridge.observes.lock().unwrap().clone();
        let scheduled = events
            .iter()
            .any(|event| matches!(event, ObserveEvent::CompactScheduled { .. }));
        let started = events
            .iter()
            .any(|event| matches!(event, ObserveEvent::CompactStarted { .. }));
        let compacted = events
            .iter()
            .any(|event| matches!(event, ObserveEvent::MessagesCompacted { .. }));
        if scheduled && started && compacted {
            return events;
        }
        if std::time::Instant::now() > deadline {
            panic!("等待子代理 compact 事件超时：{events:?}");
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(super) fn assert_compact_events(events: &[ObserveEvent], child_id: &str) {
    let expected_agent_id = peri_agent::session::subagent::agent_id_from_child_thread(child_id);
    let scheduled = events
        .iter()
        .find(|event| matches!(event, ObserveEvent::CompactScheduled { .. }))
        .expect("缺少 CompactScheduled");
    let started = events
        .iter()
        .find(|event| matches!(event, ObserveEvent::CompactStarted { .. }))
        .expect("缺少 CompactStarted");
    let compacted = events
        .iter()
        .find(|event| matches!(event, ObserveEvent::MessagesCompacted { .. }))
        .expect("缺少 MessagesCompacted");
    for event in [scheduled, started, compacted] {
        let agent_id = match event {
            ObserveEvent::CompactScheduled { agent_id, .. }
            | ObserveEvent::CompactStarted { agent_id, .. }
            | ObserveEvent::MessagesCompacted { agent_id, .. } => *agent_id,
            _ => unreachable!(),
        };
        assert_eq!(
            agent_id, expected_agent_id,
            "compact 事件必须归属子代理身份: {event:?}"
        );
    }
    match compacted {
        ObserveEvent::MessagesCompacted {
            summary, messages, ..
        } => {
            assert!(
                summary.contains("COMPACT_SUMMARY"),
                "摘要事件必须携带摘要正文: {summary}"
            );
            assert!(
                messages
                    .iter()
                    .any(|message| message.content().contains("COMPACT_SUMMARY")),
                "MessagesCompacted 可见快照必须包含摘要消息"
            );
        }
        _ => unreachable!(),
    }
}

pub(super) fn assert_requests_compacted(
    requests: &[ModelRequest],
    config: &CompactConfig,
    window: u32,
    expected_tail_marker: &str,
) {
    let threshold = threshold_tokens(config, window);
    assert!(
        requests
            .iter()
            .any(|request| request_text(request).contains("RESULT-0 ")),
        "压缩前应已发送含早期工具结果的请求"
    );
    let summary_index = requests
        .iter()
        .position(|request| request_text(request).contains("COMPACT_SUMMARY"))
        .expect("压缩后的请求必须携带摘要消息");
    let summary_request = &requests[summary_index];
    let summary_text = request_text(summary_request);
    assert!(
        !summary_text.contains("RESULT-0 "),
        "摘要后的活跃前缀不得保留已压缩的早期工具结果"
    );
    let summary_estimate = request_estimate(summary_request);
    assert!(
        summary_estimate < threshold,
        "压缩后的下一请求估算 {summary_estimate} 必须低于阈值 {threshold}"
    );
    for request in &requests[summary_index..] {
        let estimate = request_estimate(request);
        assert!(
            estimate < threshold,
            "压缩后请求估算 {estimate} 必须保持在阈值 {threshold} 以下"
        );
    }
    for request in requests {
        let estimate = request_estimate(request);
        assert!(
            estimate < u64::from(window),
            "请求估算 {estimate} 不得超过上下文窗口 {window}"
        );
    }
    let final_text = request_text(requests.last().expect("至少一次请求"));
    assert!(
        final_text.contains(expected_tail_marker),
        "保留尾部不得丢失最新工具结果: {expected_tail_marker}"
    );
}

/// 从持久快照读取活跃（未排除）消息；压缩通过排除旧条目 + 原位摘要落地。
pub(super) async fn active_messages(
    host: &HostFixture,
    child_id: &str,
    include_ancestor: bool,
) -> Vec<BaseMessage> {
    let snapshot = host
        .fixture
        .facade()
        .load_session_snapshot(&child_id.to_string())
        .await
        .unwrap();
    let mut messages = Vec::new();
    if include_ancestor {
        messages.extend(
            snapshot
                .inherited
                .payloads
                .iter()
                .filter_map(|payload| payload.as_message().cloned()),
        );
    }
    for payload in &snapshot.payloads {
        let excluded = snapshot
            .flags
            .get(&payload.id())
            .is_some_and(|flags| flags.excluded);
        if !excluded {
            if let Some(message) = payload.as_message() {
                messages.push(message.clone());
            }
        }
    }
    messages
}
