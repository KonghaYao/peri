use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::agent::stages::context::StageContextBuilder;

/// 子任务交接和完成提醒的只读活动探针
#[derive(Clone)]
pub struct AsyncContext {
    /// 本次 child 执行唯一收尾窗口；None 表示通用会话（主会话/工作流）。
    pub child_settlement: Option<Arc<crate::session::subagent::ChildSettlementWindow>>,
    /// 截止后才被 Receive 落库、尚未推理的消息（交接 receipt 的处理义务）。
    pub received_after_deadline: Arc<parking_lot::Mutex<Vec<peri_acp_types::messages::MessageId>>>,
    /// 已准入 Act 产生、尚未被 Reason 读取的 tool call 身份。
    pub unprocessed_tool_calls: Arc<parking_lot::Mutex<Vec<String>>>,
    pub background_activity: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// Child runner observes a hook's explicit stop before considering a shell reminder.
    pub hook_stop_requested: Option<Arc<AtomicBool>>,
}

impl StageContextBuilder {
    /// 设置完成提醒可见的后台活动探针（见 [`AsyncContext::background_activity`]）。
    #[must_use]
    pub fn with_background_activity(mut self, probe: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.async_ctx.background_activity = Some(probe);
        self
    }
}

impl Debug for AsyncContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncContext")
            .field("child_settlement_present", &self.child_settlement.is_some())
            .field(
                "background_activity_present",
                &self.background_activity.is_some(),
            )
            .field(
                "hook_stop_requested_present",
                &self.hook_stop_requested.is_some(),
            )
            .finish_non_exhaustive()
    }
}
