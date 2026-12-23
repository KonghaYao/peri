//! standalone transport 的 SSE 续读回归（Issue #610）。
//!
//! 两条时序都走真实 HTTP + SSE 握手：一条在工具执行中由 GET 接管，另一条在旧 POST
//! 流完成后只凭 priming cursor 续读；两者都依赖 rmcp 请求级通道的缓存与接管，
//! 断线重连不得重复执行工具。rmcp 3.16.0 的 `Last-Event-ID` 是 exclusive replay：
//! 从游标之后的下一个 index 开始重放，priming 事件（index 0）不再重放。
//! 请求级通道缓存与 completed cache 由 rmcp 3.16.0 上游在 `session/local.rs`
//! 实现（仓库补丁不再包含该段改动）；本用例继续锁定升级后的跨版本行为，回归时
//! resume 命中 `ChannelClosed`、得到 200 空流或重复收到 priming 即失败。

use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, ServerConfig,
};
use rmcp::service::RequestContext;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::StreamableHttpService;
use rmcp::{ErrorData as McpError, RoleServer, ServerHandler};
use serde_json::{json, Value};
use tokio::sync::{Notify, Semaphore};
use tokio_util::sync::CancellationToken;

use super::http_server_config;

const WAIT: Duration = Duration::from_secs(10);
const WRITE_TOOL: &str = "write_once";
const WRITE_RESULT: &str = "written-once";
const INITIALIZE_REQUEST_ID: u64 = 1;
const WRITE_REQUEST_ID: u64 = 2;

/// 写操作观测点：执行计数 + 执行中闸门，模拟“工具执行中断线”。
struct WriteGate {
    executions: AtomicUsize,
    entered: Notify,
    release: Semaphore,
}

impl WriteGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            executions: AtomicUsize::new(0),
            entered: Notify::new(),
            release: Semaphore::new(0),
        })
    }

    fn executions(&self) -> usize {
        self.executions.load(Ordering::SeqCst)
    }

    fn release(&self) {
        self.release.add_permits(1);
    }

    async fn wait_entered(&self) {
        tokio::time::timeout(WAIT, self.entered.notified())
            .await
            .expect("工具未在时限内进入执行");
    }
}

#[derive(Clone)]
struct GatedWriteServer {
    gate: Arc<WriteGate>,
}

impl ServerHandler for GatedWriteServer {
    fn get_info(&self) -> ServerConfig {
        crate::server_info("standalone-sse-replay", env!("CARGO_PKG_VERSION"))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, McpError> {
        assert_eq!(request.name.as_ref(), WRITE_TOOL);
        self.gate.executions.fetch_add(1, Ordering::SeqCst);
        self.gate.entered.notify_one();
        let permit = self
            .gate
            .release
            .acquire()
            .await
            .map_err(|_| McpError::internal_error("write gate closed", None))?;
        permit.forget();
        Ok(CallToolResponse::Complete(CallToolResult::success(vec![
            ContentBlock::text(WRITE_RESULT),
        ])))
    }
}

/// 用生产配置入口起真实 HTTP；每用例独占端口与 session。
struct RunningServer {
    url: String,
    client: reqwest::Client,
    shutdown: CancellationToken,
    task: tokio::task::JoinHandle<()>,
}

impl RunningServer {
    async fn start(gate: Arc<WriteGate>) -> Self {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("bind test listener");
        let address = listener.local_addr().expect("test listener address");
        let shutdown = CancellationToken::new();
        let factory_gate = Arc::clone(&gate);
        let service: StreamableHttpService<GatedWriteServer, LocalSessionManager> =
            StreamableHttpService::new(
                move || {
                    Ok::<_, io::Error>(GatedWriteServer {
                        gate: Arc::clone(&factory_gate),
                    })
                },
                Default::default(),
                http_server_config(&[], shutdown.clone()),
            );
        let router = axum::Router::new().nest_service("/mcp", service);
        let serve_shutdown = shutdown.clone();
        let task = tokio::spawn(async move {
            let _ = axum::serve(listener, router)
                .with_graceful_shutdown(async move { serve_shutdown.cancelled().await })
                .await;
        });
        Self {
            url: format!("http://{address}/mcp"),
            client: reqwest::Client::new(),
            shutdown,
            task,
        }
    }

    async fn initialize(&self) -> anyhow::Result<String> {
        let mut response = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": INITIALIZE_REQUEST_ID,
                "method": "initialize",
                "params": {
                    "protocolVersion": "2025-06-18",
                    "capabilities": {},
                    "clientInfo": {"name": "standalone-sse-replay", "version": "0.0.0"}
                }
            }))
            .send()
            .await
            .context("initialize 请求失败")?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK,
            "initialize 返回 {}",
            response.status()
        );
        let session_id = response
            .headers()
            .get("mcp-session-id")
            .and_then(|value| value.to_str().ok())
            .context("initialize 响应缺少 Mcp-Session-Id")?
            .to_owned();
        let events = tokio::time::timeout(WAIT, read_all(&mut response))
            .await
            .context("initialize SSE 未在时限内结束")??;
        let reply = last_reply(&events).context("initialize 未返回回复")?;
        assert_eq!(reply.0, INITIALIZE_REQUEST_ID.to_string());
        Ok(session_id)
    }

    async fn start_write(&self, session_id: &str) -> anyhow::Result<reqwest::Response> {
        let response = self
            .client
            .post(&self.url)
            .header("content-type", "application/json")
            .header("accept", "application/json, text/event-stream")
            .header("mcp-session-id", session_id)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": WRITE_REQUEST_ID,
                "method": "tools/call",
                "params": {"name": WRITE_TOOL, "arguments": {}}
            }))
            .send()
            .await
            .context("tools/call 请求失败")?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK,
            "tools/call 返回 {}",
            response.status()
        );
        Ok(response)
    }

    async fn resume(
        &self,
        session_id: &str,
        last_event_id: &str,
    ) -> anyhow::Result<reqwest::Response> {
        let response = self
            .client
            .get(&self.url)
            .header("accept", "text/event-stream")
            .header("mcp-session-id", session_id)
            .header("last-event-id", last_event_id)
            .send()
            .await
            .context("resume 请求失败")?;
        anyhow::ensure!(
            response.status() == reqwest::StatusCode::OK,
            "resume 返回 {}",
            response.status()
        );
        Ok(response)
    }

    async fn shutdown(self) {
        self.shutdown.cancel();
        let _ = self.task.await;
    }
}

#[derive(Debug, Default, Clone)]
struct SseEvent {
    id: Option<String>,
    data: Option<String>,
}

#[derive(Default)]
struct SseReader {
    buffer: String,
}

impl SseReader {
    async fn next_event(
        &mut self,
        response: &mut reqwest::Response,
    ) -> anyhow::Result<Option<SseEvent>> {
        loop {
            if let Some(event) = self.take_event() {
                return Ok(Some(event));
            }
            match response.chunk().await.context("读取 SSE chunk 失败")? {
                Some(chunk) => self
                    .buffer
                    .push_str(std::str::from_utf8(&chunk).context("SSE 响应不是 UTF-8")?),
                None => return Ok(None),
            }
        }
    }

    fn take_event(&mut self) -> Option<SseEvent> {
        loop {
            let end = self.buffer.find("\n\n")?;
            let block = self.buffer[..end].to_owned();
            self.buffer.drain(..end + 2);
            let mut event = SseEvent::default();
            let mut has_field = false;
            for line in block.split('\n') {
                // 空行已作为分隔符消费；SSE 注释（keep-alive）不产生事件。
                if line.starts_with(':') {
                    continue;
                }
                let Some((field, value)) = line.split_once(':') else {
                    continue;
                };
                let value = value.strip_prefix(' ').unwrap_or(value);
                match field {
                    "id" => {
                        event.id = Some(value.to_owned());
                        has_field = true;
                    }
                    "data" => {
                        event.data = Some(value.to_owned());
                        has_field = true;
                    }
                    _ => {}
                }
            }
            if has_field {
                return Some(event);
            }
        }
    }
}

async fn read_all(response: &mut reqwest::Response) -> anyhow::Result<Vec<SseEvent>> {
    let mut reader = SseReader::default();
    let mut events = Vec::new();
    while let Some(event) = reader.next_event(response).await? {
        events.push(event);
    }
    Ok(events)
}

/// 只把字节读空、不解析事件：模拟客户端上层未消费后续事件，但仍能观测流已 EOF。
async fn drain_to_eof(response: &mut reqwest::Response) -> anyhow::Result<()> {
    while response
        .chunk()
        .await
        .context("读取 SSE chunk 失败")?
        .is_some()
    {}
    Ok(())
}

/// 取最后一条带 data 的事件，返回 `(JSON-RPC id, 原始 data)`。
fn last_reply(events: &[SseEvent]) -> anyhow::Result<(String, String)> {
    let event = events
        .iter()
        .rev()
        .find(|event| event.data.as_deref().is_some_and(|data| !data.is_empty()))
        .context("SSE 流未包含任何 JSON-RPC 回复")?;
    let data = event.data.clone().unwrap_or_default();
    let parsed: Value = serde_json::from_str(&data).context("回复不是 JSON")?;
    let id = parsed["id"]
        .as_u64()
        .context("回复缺少数值 id")?
        .to_string();
    Ok((id, data))
}

/// 解析请求级通道事件 ID `<index>/<request_id>`，返回 `(index, request_id)`。
fn parse_request_wise_event_id(event_id: &str) -> anyhow::Result<(usize, &str)> {
    let (index, request_id) = event_id
        .split_once('/')
        .with_context(|| format!("请求级通道事件 ID 缺少 / 分隔符: {event_id}"))?;
    let index = index
        .parse()
        .with_context(|| format!("请求级通道事件 ID index 非法: {event_id}"))?;
    Ok((index, request_id))
}

/// 最终回复必须是对应写操作的成功结果；返回 `(SSE 事件 ID, 原始 data)`。
fn assert_write_reply(events: &[SseEvent]) -> anyhow::Result<(String, String)> {
    let event = events
        .iter()
        .rev()
        .find(|event| event.data.as_deref().is_some_and(|data| !data.is_empty()))
        .context("SSE 流未包含任何 JSON-RPC 回复")?;
    let event_id = event.id.clone().context("最终回复缺少事件 ID")?;
    let data = event.data.clone().unwrap_or_default();
    let parsed: Value = serde_json::from_str(&data).context("回复不是 JSON")?;
    assert_eq!(
        parsed["id"],
        json!(WRITE_REQUEST_ID),
        "回复 id 不符: {data}"
    );
    assert_eq!(parsed["error"], Value::Null, "回复是 JSON-RPC 错误: {data}");
    assert_eq!(
        parsed["result"]["isError"],
        json!(false),
        "写操作应成功: {data}"
    );
    assert_eq!(
        parsed["result"]["content"][0]["text"],
        json!(WRITE_RESULT),
        "写操作结果内容不符: {data}"
    );
    Ok((event_id, data))
}

/// 只持有 priming cursor：客户端未消费最终回复、旧 POST 流已 EOF，续读必须从缓存
/// 重放最终回复；rmcp 3.16 exclusive replay 只返回游标之后的事件，不重复 priming。
#[tokio::test]
async fn late_resume_from_priming_cursor_replays_only_the_completed_reply() -> anyhow::Result<()> {
    let gate = WriteGate::new();
    let server = RunningServer::start(Arc::clone(&gate)).await;
    let session_id = server.initialize().await?;

    let mut response = server.start_write(&session_id).await?;
    let mut reader = SseReader::default();
    let priming = tokio::time::timeout(WAIT, reader.next_event(&mut response))
        .await
        .context("POST SSE 未在时限内送出 priming 事件")??
        .context("POST SSE 在 priming 事件前结束")?;
    let cursor = priming.id.clone().context("priming 事件缺少事件 ID")?;
    gate.wait_entered().await;
    assert_eq!(gate.executions(), 1);

    gate.release();
    // 客户端上层只处理到 priming；此后字节仍被读空以观测 EOF，但不再解析事件，
    // 因此手里的 Last-Event-ID 仍停在 priming，最终回复只能靠续读取回。
    tokio::time::timeout(WAIT, drain_to_eof(&mut response))
        .await
        .context("POST SSE 未在时限内结束")??;
    assert_eq!(gate.executions(), 1, "写操作应只执行一次");

    let mut resumed = server.resume(&session_id, &cursor).await?;
    let replayed = tokio::time::timeout(WAIT, read_all(&mut resumed))
        .await
        .context("completed 通道 resume 未在时限内结束")??;
    assert_eq!(
        replayed.len(),
        1,
        "completed 通道按 exclusive replay 只应重放最终回复，不再重复 priming，实际: {replayed:?}"
    );
    let (priming_index, priming_request) = parse_request_wise_event_id(&cursor)?;
    assert_eq!(priming_index, 0, "priming 事件 index 应为 0: {cursor}");
    let (reply_cursor, _) = assert_write_reply(&replayed)?;
    let (reply_index, reply_request) = parse_request_wise_event_id(&reply_cursor)?;
    assert_eq!(
        reply_index,
        priming_index + 1,
        "最终回复事件 ID 必须紧接 priming 递增，实际: {reply_cursor}"
    );
    assert_eq!(reply_request, priming_request, "续读应留在同一请求级通道");
    assert_eq!(gate.executions(), 1, "resume 只读缓存，不得重新执行写操作");

    server.shutdown().await;
    Ok(())
}

/// 执行中断线：工具执行中续读接管旧流，按 exclusive replay 只送出最终回复，
/// 不再重放 priming，写操作不重复执行。
#[tokio::test]
async fn resume_during_execution_replays_only_the_reply_without_reexecuting_the_write(
) -> anyhow::Result<()> {
    let gate = WriteGate::new();
    let server = RunningServer::start(Arc::clone(&gate)).await;
    let session_id = server.initialize().await?;

    let mut response = server.start_write(&session_id).await?;
    let mut reader = SseReader::default();
    let priming = tokio::time::timeout(WAIT, reader.next_event(&mut response))
        .await
        .context("POST SSE 未在时限内送出 priming 事件")??
        .context("POST SSE 在 priming 事件前结束")?;
    let cursor = priming.id.clone().context("priming 事件缺少事件 ID")?;
    gate.wait_entered().await;
    assert_eq!(gate.executions(), 1);

    let mut resumed = server.resume(&session_id, &cursor).await?;
    // 旧 POST body 结束是可观测的“resume 已接管 sender”证据：固定等待证明不了
    // attach 生效，反而会在负载下重新引入竞态。
    let mut stale_events = Vec::new();
    tokio::time::timeout(WAIT, async {
        while let Some(event) = reader.next_event(&mut response).await? {
            stale_events.push(event);
        }
        Ok::<(), anyhow::Error>(())
    })
    .await
    .context("resume 未在时限内接管旧 POST 流：旧 SSE body 仍未结束")??;
    assert!(
        stale_events.is_empty(),
        "resume 接管后旧 POST 流不应再送出事件，实际: {stale_events:?}"
    );

    gate.release();
    let events = tokio::time::timeout(WAIT, read_all(&mut resumed))
        .await
        .context("resumed SSE 未在时限内送出最终回复并结束")??;
    assert_eq!(
        events.len(),
        1,
        "exclusive replay 只应送出最终回复，不再重放 priming，实际: {events:?}"
    );
    let (priming_index, priming_request) = parse_request_wise_event_id(&cursor)?;
    assert_eq!(priming_index, 0, "priming 事件 index 应为 0: {cursor}");
    let (reply_cursor, _) = assert_write_reply(&events)?;
    let (reply_index, reply_request) = parse_request_wise_event_id(&reply_cursor)?;
    assert_eq!(
        reply_index,
        priming_index + 1,
        "最终回复事件 ID 必须紧接 priming 递增，实际: {reply_cursor}"
    );
    assert_eq!(reply_request, priming_request, "续读应留在同一请求级通道");
    assert_ne!(reply_cursor, cursor, "最终回复必须带新事件 ID");
    assert_eq!(gate.executions(), 1, "断线重连不得重复执行写操作");

    server.shutdown().await;
    Ok(())
}
