//! Diagnostic errors shared by the worker lifecycle and file bridge.
//! The Sandbox v1 HTTP API maps these to [`crate::v1::Problem`].

use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;
use thiserror::Error;

const JSON_CONTENT_TYPE: &str = "application/json; charset=utf-8";

/// 稳定诊断错误码。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorCode {
    /// 启动配置非法（bind、token、根目录、idle 阈值）。
    InvalidConfig,
    /// 旧 settings schema 读不懂（只读校验，不写回）。
    InvalidOptions,
    /// 请求体形状或 URL 百分号编码非法。
    InvalidRequest,
    /// 文件桥的逻辑路径/过滤目录不符合 `/workspace` 规则。
    InvalidFilePath,
    /// 文件桥的工作区布局不是本服务管理的 `<root>/<sandboxId>/workspace`。
    FileConflict,
    /// 受管理路径上的信任冲突（符号链接、属主或权限不符）。
    Conflict,
    /// 文件桥的扫描预算或文件大小超限。
    FileTooLarge,
    /// 文件桥写入的全局/每目标队列已满。
    WriteQueueFull,
    /// 文件桥写入超时，文件可能已提交。
    WriteOutcomeUnknown,
    /// `GET /v1/sandboxes/{id}` 找不到绑定。
    SandboxNotFound,
    /// 未匹配的路由。
    NotFound,
    /// `bindings.json` 不是合法 JSON 或不符合 v1 schema。
    BindingsInvalid,
    /// `bindings.json` 不是普通文件或权限宽于 0600。
    BindingsInsecure,
    /// provider 选择或平台不受支持（doctor 检测）。
    UnsupportedEnvironment,
    /// worker 启动失败（spawn、握手超时、协议错误）。
    StartFailed,
    /// worker 在就绪握手前退出。
    BackendExited,
    /// worker 停止超时，无法证实整组已退出。
    StopIncomplete,
    /// 运行中实例的 MCP 转发不可用。
    McpUnavailable,
    /// 服务自身的未预期失败（监听循环等）。
    InternalError,
}

impl ErrorCode {
    /// 线协议字符串。
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::InvalidConfig => "invalid_config",
            Self::InvalidOptions => "invalid_options",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidFilePath => "invalid_file_path",
            Self::FileConflict => "file_conflict",
            Self::Conflict => "conflict",
            Self::FileTooLarge => "file_too_large",
            Self::WriteQueueFull => "write_queue_full",
            Self::WriteOutcomeUnknown => "write_outcome_unknown",
            Self::SandboxNotFound => "sandbox_not_found",
            Self::NotFound => "not_found",
            Self::BindingsInvalid => "bindings_invalid",
            Self::BindingsInsecure => "bindings_insecure",
            Self::UnsupportedEnvironment => "unsupported_environment",
            Self::StartFailed => "start_failed",
            Self::BackendExited => "backend_exited",
            Self::StopIncomplete => "stop_incomplete",
            Self::McpUnavailable => "mcp_unavailable",
            Self::InternalError => "internal_error",
        }
    }

    /// 对应 HTTP 状态码。
    ///
    /// `bindings_invalid`/`bindings_insecure` 走 Bun `swarmErrorStatus` 的
    /// 默认分支（500）：它们只可能来自服务自身的持久化失败。
    #[must_use]
    pub fn status(self) -> StatusCode {
        match self {
            Self::InvalidConfig
            | Self::InvalidOptions
            | Self::InvalidRequest
            | Self::InvalidFilePath => StatusCode::BAD_REQUEST,
            Self::SandboxNotFound | Self::NotFound => StatusCode::NOT_FOUND,
            // 文件桥的 409/413 沿用 Bun `swarmErrorStatus` 的冻结映射；
            // `conflict` 是 Bun `SandboxError('conflict')`（不可信沙箱 tmp）的 409。
            Self::FileConflict | Self::Conflict => StatusCode::CONFLICT,
            Self::FileTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            // 文件桥写入的队列满与超时都是可重试的 503（Bun `swarmErrorStatus`）。
            Self::WriteQueueFull | Self::WriteOutcomeUnknown => StatusCode::SERVICE_UNAVAILABLE,
            Self::McpUnavailable => StatusCode::BAD_GATEWAY,
            // Bun `SandboxError` 的 start_failed/backend_exited 映射 502。
            Self::StartFailed | Self::BackendExited => StatusCode::BAD_GATEWAY,
            Self::StopIncomplete => StatusCode::INTERNAL_SERVER_ERROR,
            Self::BindingsInvalid
            | Self::BindingsInsecure
            | Self::UnsupportedEnvironment
            | Self::InternalError => StatusCode::INTERNAL_SERVER_ERROR,
        }
    }
}

/// 带错误码的诊断错误；`Display` 只用于日志与 CLI，不进入响应体。
#[derive(Debug, Error)]
#[error("[{}] {message}", code.as_str())]
pub struct SwarmError {
    code: ErrorCode,
    message: String,
}

impl SwarmError {
    /// 构造一条错误。
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    /// 错误码。
    #[must_use]
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    /// 诊断消息。
    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl IntoResponse for SwarmError {
    fn into_response(self) -> Response {
        let (code, message) = (self.code, self.message);
        let body = json!({"error": {"code": code.as_str(), "message": message}}).to_string();
        (
            code.status(),
            [(header::CONTENT_TYPE, JSON_CONTENT_TYPE)],
            body,
        )
            .into_response()
    }
}
