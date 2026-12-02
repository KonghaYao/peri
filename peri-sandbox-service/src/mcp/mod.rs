//! MCP 外层转发：`/sandboxes/{id}/mcp` 的冷态快照、请求转发与订阅。
//!
//! 转发链路（S3）：
//! - 外层只剥 hop-by-hop/外层凭据，`mcp-*` 原样透传，再插入每实例的内层 Bearer；
//! - 内层是**进程内**的 `StreamableHttpService`，上游是同一 worker 的 stdio MCP，
//!   经 `peri_middlewares::mcp::upstream_proxy::UpstreamProxy` 透明转发；
//! - 内层协议固定 `2026-07-28`，通知应答补 `mcp-protocol-version`；
//! - `subscriptions/listen` 在外层直接对 worker peer 建立订阅，按 Bun 基线输出
//!   ACK、keepalive、complete 与 1 MiB 上限；
//! - 请求占用由 [`crate::lifecycle::RequestGuard`] 挂在响应体上，body 读完/断开才释放。

pub mod backend;
pub mod cold;
pub mod headers;
pub mod proxy;
pub mod subscription;
pub mod tasks;

/// 内层 MCP 协议版本；冷态应答与 202 通知头都使用它。
pub const MCP_PROTOCOL_VERSION: &str = "2026-07-28";

/// 内层请求体上限（Bun `MAX_REQUEST_BYTES`）。
pub const MAX_REQUEST_BYTES: usize = 8 * 1024 * 1024;
/// 内层响应流上限（Bun `MAX_RESPONSE_BYTES`）。
pub const MAX_RESPONSE_BYTES: usize = 33 * 1024 * 1024;
/// 单条订阅通知上限（Bun `MAX_LISTEN_NOTIFICATION_BYTES`）。
pub const MAX_LISTEN_NOTIFICATION_BYTES: usize = 1024 * 1024;
/// 订阅 ACK 前最多缓存的条数（Bun `MAX_PRE_ACK_NOTIFICATIONS`）。
pub const MAX_PRE_ACK_NOTIFICATIONS: usize = 64;
/// 订阅空闲 keepalive 周期（Bun `KEEPALIVE_MS`）。
pub const KEEPALIVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
/// 慢请求体读取上限（Bun inner `requestTimeout`）。
pub const REQUEST_BODY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

/// 单次代理请求的错误；映射到 Bun 内层同形错误体。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProxyError {
    /// 请求体超过 8 MiB。
    RequestTooLarge,
    /// 15s 内没有读完请求体。
    RequestTimeout,
    /// 请求体读取失败（客户端断开）。
    RequestUnreadable,
}

impl ProxyError {
    /// 对应的 HTTP 状态码。
    #[must_use]
    pub fn status(&self) -> axum::http::StatusCode {
        match self {
            Self::RequestTooLarge => axum::http::StatusCode::PAYLOAD_TOO_LARGE,
            Self::RequestTimeout => axum::http::StatusCode::REQUEST_TIMEOUT,
            Self::RequestUnreadable => axum::http::StatusCode::BAD_REQUEST,
        }
    }

    /// Bun 内层错误体里的固定文案。
    #[must_use]
    pub fn message(&self) -> &'static str {
        match self {
            Self::RequestTooLarge => "request too large",
            Self::RequestTimeout => "request timeout",
            Self::RequestUnreadable => "request body could not be read",
        }
    }
}

impl std::fmt::Display for ProxyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.message())
    }
}

impl std::error::Error for ProxyError {}
