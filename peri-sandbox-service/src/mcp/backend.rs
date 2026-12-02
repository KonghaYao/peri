//! 每沙箱的进程内 MCP 服务。
//!
//! worker 的 stdio 由一个 `UpstreamProxy` 持有；本模块把同一个代理包装成
//! `StreamableHttpService`，外层代理直接调用该 tower service，不经过 loopback
//! 端口，因此没有第二次 token/Host/Origin 校验，也不会出现端口生命周期问题。
//!
//! 协议版本固定为 `2026-07-28`：`UpstreamProxy::with_downstream_protocol_version`
//! 让 `initialize` 与期间协商只接受该版本，避免把 worker 的旧协议镜像给外层。

use std::sync::Arc;
use std::time::SystemTime;

use axum::body::Body;
use axum::http::Request;
use axum::response::Response;
use peri_middlewares::mcp::upstream_proxy::{UpstreamConnection, UpstreamProxy};
use rmcp::service::Peer;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::RoleClient;
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

use crate::mcp::tasks::TaskTracker;
use crate::mcp::{KEEPALIVE_INTERVAL, MAX_REQUEST_BYTES};

type Service = StreamableHttpService<UpstreamProxy, LocalSessionManager>;

/// 一个运行中沙箱的内层 MCP 状态。
pub struct SandboxMcp {
    service: Service,
    peer: Peer<RoleClient>,
    connection: UpstreamConnection,
    proxy: UpstreamProxy,
    provider_version: String,
    inner_token: String,
    cancellation: CancellationToken,
    tasks: Arc<TaskTracker>,
}

impl std::fmt::Debug for SandboxMcp {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("SandboxMcp")
            .field("provider_version", &self.provider_version)
            .field("tasks", &self.tasks.tracked_tasks())
            .finish_non_exhaustive()
    }
}

impl SandboxMcp {
    /// 由已握手的上游代理构造进程内服务。
    #[must_use]
    pub fn new(
        proxy: UpstreamProxy,
        connection: UpstreamConnection,
        provider_version: String,
    ) -> Self {
        let cancellation = CancellationToken::new();
        let mut config = StreamableHttpServerConfig::default();
        // GET/DELETE 语义与 Bun inner 对齐；2026-07-28 仍按 SEP-2567 无状态处理。
        config.legacy_session_mode = true;
        config.sse_keep_alive = Some(KEEPALIVE_INTERVAL);
        // 进程内调用：外层代理已经剥离并重建 Host，不再做一次 DNS rebinding 校验。
        config.allowed_hosts.clear();
        config.max_request_body_bytes = MAX_REQUEST_BYTES;
        config.cancellation_token = cancellation.clone();
        config.stateless_protocol_metadata_required = true;
        let service_proxy = proxy.clone();
        let service = StreamableHttpService::new(
            move || Ok(service_proxy.clone()),
            Arc::new(LocalSessionManager::default()),
            config,
        );
        Self {
            service,
            peer: connection.peer().clone(),
            connection,
            proxy,
            provider_version,
            inner_token: inner_token(),
            cancellation,
            tasks: Arc::new(TaskTracker::new()),
        }
    }

    /// worker 上游是否仍可用；断线后外层映射 502。
    #[must_use]
    pub fn is_available(&self) -> bool {
        self.proxy.is_ready()
    }

    /// worker 上报的 provider 版本。
    #[must_use]
    pub fn provider_version(&self) -> &str {
        &self.provider_version
    }

    /// 内层 Bearer；只用于转发头，不进入日志或管理面投影。
    #[must_use]
    pub fn inner_token(&self) -> &str {
        &self.inner_token
    }

    /// worker 的 rmcp peer（订阅与任务对账使用）。
    #[must_use]
    pub fn peer(&self) -> &Peer<RoleClient> {
        &self.peer
    }

    /// 把外层请求交给进程内 Streamable HTTP 服务。
    pub async fn handle_http(&self, request: Request<Body>) -> Response {
        let service = self.service.clone();
        match service.oneshot(request).await {
            Ok(response) => {
                let (parts, body) = response.into_parts();
                Response::from_parts(parts, Body::new(body))
            }
            Err(error) => match error {},
        }
    }

    /// 观察一条外层 JSON-RPC 消息（任务记账只读）。
    pub fn observe(&self, message: &Value) {
        self.tasks.observe(message);
    }

    /// 观察一条转发给外层的 JSON-RPC 结果或通知（task / tasks-get）。
    pub fn observe_outbound(&self, message: &Value) {
        if message.get("method").is_some() {
            self.tasks.observe(message);
        } else {
            self.tasks.observe_response(message);
        }
    }

    /// idle 扫描的任务面；不确定时触发后台 `shell_task_list` 对账。
    #[must_use]
    pub fn tasks_busy(&self) -> bool {
        if self.tasks.is_busy() {
            self.tasks.spawn_reconcile(self.peer.clone());
            true
        } else {
            false
        }
    }

    /// 停止时取消所有进行中的 HTTP 会话与上游客户端。
    pub fn shutdown(&self) {
        self.connection.shutdown();
        self.cancellation.cancel();
    }
}

/// 每实例内层 token：不使用随机数 crate，按时间/进程/计数器做域分离摘要。
fn inner_token() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|duration| duration.as_nanos())
        .unwrap_or_default();
    let digest = Sha256::digest(
        format!(
            "peri-sandbox-inner-token:{nanos}:{}:{counter}",
            std::process::id()
        )
        .as_bytes(),
    );
    let mut token = String::with_capacity(64);
    for byte in digest.iter() {
        use std::fmt::Write;
        let _ = write!(token, "{byte:02x}");
    }
    token
}
