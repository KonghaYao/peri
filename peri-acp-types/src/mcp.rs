//! MCP subscriptions 端口契约（2026-07-28 `subscriptions/listen`）。
//!
//! 由 `peri-middlewares` 的 `McpClientPool` 实现：连接协商 2026-07-28 协议后
//! 建立订阅长流，收到 `notifications/resources/updated` 时按通知 `_meta`
//! 声明向会话 inbox 投递 Defer 或 Info；缺省资源更新仍为
//! Defer，可唤醒 idle executor 回复外部消息。
//!
//! 装配方向（与 cron 端口同构）：
//! `SessionManager`（peri-acp）在 session 创建时调用 `register_inbox`，
//! `close_session` 时调用 `unregister_inbox`；通知转发与唤醒由实现方完成。

use std::any::Any;
use std::sync::Arc;

use serde::Deserialize;
use serde::Serialize;

use crate::session::InboxHandle;

/// Peri extension on an MCP notification's `_meta`: queue scheduling intent.
pub const MCP_MESSAGE_KIND_META_KEY: &str = "peri/messageKind";

/// 通知到达时的消费侧调度意图（`defer` 唤醒 / `info` 仅注入）。
///
/// 既用于通知 `_meta` 的 Peri 扩展，也用于配置里的事件订阅 `kind`：两处是同一
/// 词表，配置解析必须在同一处拒绝未知值，避免配置接受一个运行时不认识的词。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum McpNotificationMessageKind {
    Defer,
    Info,
}

impl McpNotificationMessageKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Defer => "defer",
            Self::Info => "info",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "defer" => Some(Self::Defer),
            "info" => Some(Self::Info),
            _ => None,
        }
    }
}

impl From<McpNotificationMessageKind> for crate::session::MessageKind {
    fn from(value: McpNotificationMessageKind) -> Self {
        match value {
            McpNotificationMessageKind::Defer => Self::Defer,
            McpNotificationMessageKind::Info => Self::Info,
        }
    }
}

/// MCP subscriptions 通知 → 会话 inbox 的桥接端口
pub trait McpSubscriptionPort: Any + Send + Sync {
    /// 注册一个会话的 inbox（session 创建 / 首次启动 bridge 时调用，幂等）。
    fn register_inbox(&self, session_id: &str, handle: InboxHandle);

    /// 注销会话的 inbox（close_session 时调用）。
    fn unregister_inbox(&self, session_id: &str);
}

impl dyn McpSubscriptionPort {
    /// 将 `Arc<dyn McpSubscriptionPort>` 还原为具体实现 `Arc<T>`
    /// （类型不符返回原 `Arc`；还原依据是对象自身 vtable 的真实 `TypeId`，
    /// 与 `<dyn crate::cron::CronSchedulerPort>::downcast_arc` 同一实现）。
    pub fn downcast_arc<T: McpSubscriptionPort + 'static>(
        self: Arc<Self>,
    ) -> Result<Arc<T>, Arc<Self>> {
        // 用 clone 探测类型；失败时返回原 Arc，保持既有 Err 语义。
        let probe = Arc::clone(&self) as Arc<dyn Any + Send + Sync>;
        match probe.downcast::<T>() {
            Ok(concrete) => Ok(concrete),
            Err(_) => Err(self),
        }
    }
}

#[cfg(test)]
#[path = "mcp_test.rs"]
mod tests;
