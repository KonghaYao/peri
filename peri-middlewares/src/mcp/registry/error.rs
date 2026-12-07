//! Registry HTTP 客户端错误（设计 §3.3 响应表）。

use peri_mcp_core::registry::RegistryUrlError;
use std::time::Duration;
use thiserror::Error;

/// 浏览 / 读版本时的可观察失败。不写配置；调用方负责展示与重试。
#[derive(Debug, Error)]
pub enum RegistryClientError {
    #[error("registry URL: {0}")]
    Url(#[from] RegistryUrlError),

    #[error("registry source {alias:?} is disabled")]
    SourceDisabled { alias: String },

    #[error("public registry source must use HTTPS (got {scheme})")]
    InsecurePublicSource { scheme: String },

    #[error("registry request timed out")]
    Timeout,

    #[error("registry TLS failure: {0}")]
    Tls(String),

    #[error("registry transport failure: {0}")]
    Transport(String),

    #[error("registry response exceeded size limit ({limit} bytes)")]
    ResponseTooLarge { limit: usize },

    #[error("registry redirect limit exceeded")]
    RedirectLimit,

    #[error("registry returned invalid JSON: {0}")]
    InvalidJson(String),

    #[error("registry bad request (HTTP {status})")]
    BadRequest { status: u16, body: String },

    #[error("registry unauthorized (HTTP {status}); anonymous read not accepted")]
    Unauthorized { status: u16, body: String },

    #[error("registry forbidden (HTTP {status}); anonymous read not accepted")]
    Forbidden { status: u16, body: String },

    #[error("registry not found (HTTP {status})")]
    NotFound { status: u16, body: String },

    #[error("registry unprocessable entity (HTTP {status})")]
    Unprocessable { status: u16, body: String },

    /// 429；`retry_after` 来自 `Retry-After`（秒或 HTTP-date 相对现在的延迟）。
    #[error("registry rate limited (HTTP 429)")]
    RateLimited {
        retry_after: Option<Duration>,
        body: String,
    },

    #[error("registry server error (HTTP {status})")]
    Server { status: u16, body: String },

    #[error("unexpected registry HTTP status {status}")]
    UnexpectedStatus { status: u16, body: String },
}

impl RegistryClientError {
    /// 限流时的建议等待；其它错误为 `None`。
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::RateLimited { retry_after, .. } => *retry_after,
            _ => None,
        }
    }

    pub fn http_status(&self) -> Option<u16> {
        match self {
            Self::BadRequest { status, .. }
            | Self::Unauthorized { status, .. }
            | Self::Forbidden { status, .. }
            | Self::NotFound { status, .. }
            | Self::Unprocessable { status, .. }
            | Self::Server { status, .. }
            | Self::UnexpectedStatus { status, .. } => Some(*status),
            Self::RateLimited { .. } => Some(429),
            _ => None,
        }
    }
}
