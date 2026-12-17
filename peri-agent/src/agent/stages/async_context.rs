use std::fmt::{self, Debug, Formatter};
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use crate::agent::stages::context::StageContextBuilder;

/// 异步传输控制（run_react_loop idle 等待及完成提醒的只读后台活动判断）
#[derive(Clone)]
pub struct AsyncContext {
    /// 本次 child 执行唯一收尾窗口；None 表示通用会话（主会话/工作流）。
    pub child_settlement: Option<Arc<crate::session::subagent::ChildSettlementWindow>>,
    /// 截止后才被 Receive 落库、尚未推理的消息（交接 receipt 的处理义务）。
    pub received_after_deadline: Arc<parking_lot::Mutex<Vec<peri_acp_types::messages::MessageId>>>,
    /// 已准入 Act 产生、尚未被 Reason 读取的 tool call 身份。
    pub unprocessed_tool_calls: Arc<parking_lot::Mutex<Vec<String>>>,
    pub idle_wait_enabled: bool,
    pub idle_should_wait: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// 完成提醒准入使用的后台活动事实。
    ///
    /// 不复用 `idle_should_wait`：coordinator 的 turn 退出忽略 detach 的 Agent，
    /// 但 Todo/Goal 仍须看到这些 Agent 在运行，不能在后台期间主动续跑。
    /// `None` 时回落 `idle_should_wait`，保持 child/测试的既有语义。
    pub background_activity: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// 有界等待到期且仍有未结算任务时返回交接快照（只返回一次）。
    /// `idle_should_wait` 返回 false 后由 loop 退出路径消费。
    pub pending_handoff: Option<
        Arc<dyn Fn() -> Option<crate::agent::async_tasks::handoff::PendingHandoff> + Send + Sync>,
    >,
    /// 当前有界等待窗口的绝对截止时刻；idle 挂起据此设置定时器，保证
    /// 「无外部唤醒时到点退出」（`None` = 当前未在等待）。
    pub handoff_deadline: Option<Arc<dyn Fn() -> Option<tokio::time::Instant> + Send + Sync>>,
    /// Registry lifecycle signal. This is only a wake source; Receive re-checks
    /// the registry's active count after every notification.
    pub idle_registry: Option<tokio::sync::watch::Receiver<u64>>,
    /// Only print sessions wait for their Board work and final MQ delivery.
    pub board_updates: Option<tokio::sync::watch::Receiver<u32>>,
    /// 会话级 idle-suspended 标志（宿主 SessionAccessPort 注入的共享 Arc）。
    ///
    /// run_react_loop 在 await_wake 挂起期间置 true、醒来/取消时复位。
    /// 宿主 `dispatch_prompt_turn` 读取此标志把挂起期间到达的用户 prompt
    /// 注入 inbox（Prompt + wake），让挂起的 loop 立即醒来消费，而不是在
    /// per-session prompt lock 上阻塞至当前 turn 完成。
    pub idle_suspended_flag: Option<Arc<AtomicBool>>,
    /// Child runner observes a hook's explicit stop before considering a shell reminder.
    pub hook_stop_requested: Option<Arc<AtomicBool>>,
}

impl StageContextBuilder {
    #[must_use]
    pub fn with_idle_waiting(mut self) -> Self {
        self.async_ctx.idle_wait_enabled = true;
        self
    }

    #[must_use]
    pub fn with_idle_registry(mut self, receiver: tokio::sync::watch::Receiver<u64>) -> Self {
        self.async_ctx.idle_registry = Some(receiver);
        self
    }

    /// 设置 idle 时是否应该 await_wake 的判断 closure。
    /// 返回 true → 主 agent 有未完成异步任务，需要 await_wake 等结果续跑。
    /// 返回 false → 直接退出 loop，避免正常对话 loading 卡死。
    #[must_use]
    pub fn with_idle_should_wait(mut self, probe: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.async_ctx.idle_should_wait = Some(probe);
        self
    }

    /// 设置完成提醒可见的后台活动探针（见 [`AsyncContext::background_activity`]）。
    #[must_use]
    pub fn with_background_activity(mut self, probe: Arc<dyn Fn() -> bool + Send + Sync>) -> Self {
        self.async_ctx.background_activity = Some(probe);
        self
    }

    /// 有界等待到期时的交接快照探针（见 [`AsyncContext::pending_handoff`]）。
    #[must_use]
    pub fn with_pending_handoff(
        mut self,
        probe: Arc<
            dyn Fn() -> Option<crate::agent::async_tasks::handoff::PendingHandoff> + Send + Sync,
        >,
    ) -> Self {
        self.async_ctx.pending_handoff = Some(probe);
        self
    }

    /// 有界等待窗口的截止时刻探针（idle 挂起据此设置定时器）。
    #[must_use]
    pub fn with_handoff_deadline(
        mut self,
        probe: Arc<dyn Fn() -> Option<tokio::time::Instant> + Send + Sync>,
    ) -> Self {
        self.async_ctx.handoff_deadline = Some(probe);
        self
    }

    /// 设置会话级 idle-suspended 标志（await_wake 挂起期间置 true；宿主
    /// `dispatch_prompt_turn` 据此把挂起期间到达的用户 prompt 注入 inbox）。
    #[must_use]
    pub fn with_idle_suspended_flag(mut self, flag: Arc<AtomicBool>) -> Self {
        self.async_ctx.idle_suspended_flag = Some(flag);
        self
    }
}

impl Debug for AsyncContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AsyncContext")
            .field("child_settlement_present", &self.child_settlement.is_some())
            .field("idle_wait_enabled", &self.idle_wait_enabled)
            .field("idle_should_wait_present", &self.idle_should_wait.is_some())
            .field(
                "background_activity_present",
                &self.background_activity.is_some(),
            )
            .field("pending_handoff_present", &self.pending_handoff.is_some())
            .field("handoff_deadline_present", &self.handoff_deadline.is_some())
            .field("idle_registry_present", &self.idle_registry.is_some())
            .field(
                "idle_suspended_flag_present",
                &self.idle_suspended_flag.is_some(),
            )
            .field(
                "hook_stop_requested_present",
                &self.hook_stop_requested.is_some(),
            )
            .finish_non_exhaustive()
    }
}
