//! Hook 按阶段暴露的真实能力；StateView 不携带可变 queue/catalog 句柄。
//!
//! 底层适配器实现 MiddlewareState，hook 只能看到对应的窄接口。
//! 消息替换仅在 before_input 提供，其余阶段不能修改输入缓存。

use crate::agent::stages::SharedToolMap;
use crate::error::AgentResult;
use crate::messages::BaseMessage;
use crate::messages::MessageId;
use crate::middleware::state::MiddlewareState;
use crate::session::queue::ProducerQueue;
use crate::session::tool_catalog::StartupToolUpdate;
use crate::session::MessageKind;
use crate::session::MessagePolicy;
use crate::session::MessageSource;
use crate::session::QueuedMessage;

/// 只读消息与 turn 元数据，不暴露队列或工具目录。
///
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::StateView;
/// fn cannot_mutate_catalog(state: &dyn StateView) {
///     state.local_tools().expect("the example requires a local tool catalog").write().clear();
/// }
/// ```
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::StateView;
/// fn cannot_mutate_queue(state: &dyn StateView) {
///     state.v2_producer().drain_all();
/// }
/// ```
pub trait StateView: Send + Sync {
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding>;
    /// 本 hook 所处 session 的 canonical 身份。
    ///
    /// 与 [`Self::execution_binding`] 同源（canonical 阶段投影必须同时给出
    /// 二者）；`None` 仅出现在 legacy / 测试适配器，表示该状态没有可信 session
    /// 事实——需要交互归属（审批 / 提问）的 middleware 必须据此拒绝，不得伪造。
    fn session_id(&self) -> Option<&str> {
        None
    }
    /// 本次执行的**交互归属事实**（谁在问）。
    ///
    /// 归属是给 session 交互路由的输入，只能来自真实执行事实（turn 绑定 / App
    /// 附件 / Host 入口）。`None` = 本状态没有可信归属：需要交互的 middleware
    /// 必须显式拒绝，不得从 `session_id` / `execution_binding` 二次拼装，也不得
    /// 伪造归属。
    fn interaction_attribution(
        &self,
    ) -> Option<peri_acp_types::interaction::InteractionAttribution> {
        None
    }
    #[must_use]
    fn cwd(&self) -> &str;
    #[must_use]
    fn messages(&self) -> &[BaseMessage];
    /// 当前 turn 的 ReAct step；`None` = 本次执行没有活跃 turn。
    ///
    /// turn 来源的执行恒为 `Some`；idle（无 turn）执行必须显式处理 `None`，
    /// 不得把 `0` 当作「第一步」的替身。
    fn current_step(&self) -> Option<usize>;
}

/// 追加消息；生产适配器同时写入 transcript 与本次 hook 缓存。
pub trait MessageAppend: Send + Sync {
    fn add_message(&mut self, message: BaseMessage);
}

/// 按已有 ID 替换输入消息；输入准备链结束后（包括 Err）统一 reconcile。
pub trait MessageReplace: Send + Sync {
    #[must_use]
    fn replace_message(&mut self, message: BaseMessage) -> bool;
}

/// 显式队列能力：只暴露生产者面（入队与只读查询），不交出队列 owner。
///
/// Hook 不得取得完整 [`MessageQueue`](crate::session::MessageQueue)：
/// `drain_all` / `take_owner` 属于 Receive 生命周期所有权。需要读取队列的
/// middleware 使用生产者面的只读查询（`query` / `snapshot`）。
///
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::QueueState;
/// fn cannot_drain(state: &dyn QueueState) {
///     state.v2_producer().drain_all();
/// }
/// ```
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::QueueState;
/// fn cannot_own(state: &dyn QueueState) {
///     state.v2_producer().owner();
/// }
/// ```
pub trait QueueState: Send + Sync {
    /// 会话级 mailbox 的生产者面（与 Receive 消费的是同一实例）。
    #[must_use]
    fn v2_producer(&self) -> ProducerQueue<'_>;
    fn enqueue_v2_message(&self, msg: QueuedMessage);
}

/// Reason 目录重绑能力；目录访问与刷新产生的 recall 在同一阶段提交。
pub trait CatalogState: Send + Sync {
    fn notifications(&self) -> Option<&dyn QueueState> {
        None
    }
    fn local_tools(&self) -> Option<&SharedToolMap>;
    fn tool_source(&self, _name: &str) -> Option<crate::session::tool_catalog::ToolSource> {
        None
    }
    fn push_recall(&mut self, item: String);
}

/// 本次 Receive 接纳的用户输入身份；空集合不能回退扫描历史。
pub trait InputBatchState: Send + Sync {
    fn is_first(&self) -> bool;
    /// None 仅表示 legacy 适配器没有批次信息。
    fn input_message_ids(&self) -> Option<&[MessageId]>;
}

/// 输入批次注入能力：向本次输入准备追加注入消息（附件 / 预载的假工具调用与结果）。
///
/// 只允许输入准备阶段使用，消息同步写入本次缓存与 transcript。
///
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::AfterToolState;
/// fn cannot_append_input(state: &mut dyn AfterToolState, message: peri_agent::messages::BaseMessage) {
///     state.append_input_message(message);
/// }
/// ```
pub trait InputBatchAppend: Send + Sync {
    fn append_input_message(&mut self, message: BaseMessage);
}

/// 每批输入准备：读取本批身份、按稳定 ID 替换附件并注入本批内容，
/// 不暴露工具目录或队列。
pub trait BeforeInputState:
    StateView + InputBatchState + MessageReplace + InputBatchAppend
{
}

/// 单向提交到本批执行栈，取消或失败时随批次释放。
pub trait BaselineSink {
    fn save_baseline(&mut self, call_id: &str, text: String);
}

impl BaselineSink for std::collections::HashMap<String, String> {
    fn save_baseline(&mut self, call_id: &str, text: String) {
        self.insert(call_id.to_owned(), text);
    }
}

/// 工具审批仅观察状态，工具参数修改通过 ToolCall 返回值表达。
///
/// ```compile_fail,E0599
/// use peri_agent::{messages::BaseMessage, middleware::capabilities::BeforeToolState};
/// fn cannot_edit_input(state: &mut dyn BeforeToolState, message: BaseMessage) {
///     state.replace_message(message);
/// }
/// ```
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::BeforeToolState;
/// fn cannot_change_turn(state: &mut dyn BeforeToolState) {
///     state.set_current_step(99);
/// }
/// ```
pub trait BeforeToolState: StateView {
    /// 所有权交给本批执行栈，提前退出也随批次释放。
    fn baseline_sink(&mut self) -> Option<&mut dyn BaselineSink> {
        None
    }
    /// Identity of the pinned execution target, indexed by immutable call ID.
    fn tool_origin(&self, _call_id: &str) -> Option<BoundToolOrigin> {
        None
    }
}

/// Read-only source facts for approval; no callable tool or mutable catalog handle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BoundToolOrigin {
    pub mcp_server_name: Option<String>,
    pub mcp_tool_name: Option<String>,
    pub builtin_mcp_instance: Option<String>,
}

/// 工具完成：观察状态并调度队列通知，不修改 transcript。
///
/// ```compile_fail,E0599
/// use peri_agent::{messages::BaseMessage, middleware::capabilities::AfterToolState};
/// fn cannot_append_history(state: &mut dyn AfterToolState, message: BaseMessage) {
///     state.add_message(message);
/// }
/// ```
pub trait AfterToolState: StateView + QueueState {
    fn take_baseline(&mut self, _call_id: &str) -> Option<String> {
        None
    }
}

/// 批次完成（工具结果已提交）后的窄反馈能力：只回注有界反馈 / 显式停止意图，
/// 由 Receive 唯一消费；不提供 transcript 追加、消息替换或目录写访问。
///
/// ```compile_fail,E0599
/// use peri_agent::{messages::BaseMessage, middleware::capabilities::AfterToolsBatchState};
/// fn cannot_append_history(state: &mut dyn AfterToolsBatchState, message: BaseMessage) {
///     state.add_message(message);
/// }
/// ```
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::AfterToolsBatchState;
/// fn cannot_edit_cached_input(state: &mut dyn AfterToolsBatchState, message: peri_agent::messages::BaseMessage) {
///     state.replace_message(message);
/// }
/// ```
pub trait AfterToolsBatchState: StateView {
    /// Block：回注有界修正反馈，驱动下一次模型请求看到问题并修正。
    fn enqueue_batch_feedback(
        &mut self,
        reminder: peri_acp_types::system_reminder::TrustedSystemReminder,
    );

    /// continue:false：投递显式停止意图（不唤醒、不发起额外模型请求）。
    fn enqueue_stop_intent(
        &mut self,
        reminder: peri_acp_types::system_reminder::TrustedSystemReminder,
    );
}

/// Agent 结束：观察结果并经队列投递 goal/stop/todo 反馈。
///
/// ```compile_fail,E0599
/// use peri_agent::{messages::BaseMessage, middleware::capabilities::AfterAgentState};
/// fn cannot_edit_history(state: &mut dyn AfterAgentState, message: BaseMessage) {
///     state.replace_message(message);
/// }
/// ```
pub trait AfterAgentState: StateView + QueueState + BackgroundActivity {}

/// 只读后台活动判断，复用 Receive 等待的 session task 事实，不暴露管理器写权限。
pub trait BackgroundActivity: Send + Sync {
    #[must_use]
    fn has_active_background_tasks(&self) -> bool;
}

impl<T: MiddlewareState + ?Sized> BackgroundActivity for T {
    fn has_active_background_tasks(&self) -> bool {
        MiddlewareState::has_active_background_tasks(self)
    }
}

/// 会话的系统 MCP 准入端口，只有 MCP 提供者装配，未满足依赖时不能进入 Compact。
#[async_trait::async_trait]
pub trait SystemMcp: Send + Sync {
    async fn ensure_ready(&self, state: &mut dyn StartupState) -> AgentResult<()>;
    fn connection_summary(&self) -> AgentResult<Option<QueuedMessage>> {
        Ok(None)
    }
}

/// 启动闸门（首批输入准备完成后、Compact 前）真实支持的能力：只暂存与取出本次
/// 准入的候选工具更新，不暴露 transcript、队列或目录写权限。
///
/// 候选经本状态传递，失败或取消时由调用方直接丢弃 state，不需要 middleware
/// 内部的 commit/discard 状态协议。
///
/// ```compile_fail,E0599
/// use peri_agent::{messages::BaseMessage, middleware::capabilities::StartupState};
/// fn cannot_append_history(state: &mut dyn StartupState, message: BaseMessage) {
///     state.add_message(message);
/// }
/// ```
/// ```compile_fail,E0599
/// use peri_agent::middleware::capabilities::StartupState;
/// fn cannot_drain_queue(state: &mut dyn StartupState) {
///     state.v2_producer().drain_all();
/// }
/// ```
pub trait StartupState: Send + Sync {
    /// 链序事实：记录当前正在执行闸门的 middleware，用于候选归属与安全错误文案。
    fn set_active_middleware(&mut self, middleware_name: &str);

    /// 暂存候选：整批静态工具（required 已提升 direct）与其必需工具身份。
    ///
    /// 一次准入只允许一个候选；重复暂存返回 Err 而不是静默覆盖。
    fn stage_startup_tools(&mut self, update: StartupToolUpdate) -> AgentResult<()>;

    /// 取出候选；未暂存返回 `None`。
    fn take_startup_tools(&mut self) -> Option<StartupToolUpdate>;
}

impl<T: MiddlewareState + ?Sized> StateView for T {
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
        MiddlewareState::execution_binding(self)
    }
    fn session_id(&self) -> Option<&str> {
        MiddlewareState::session_id(self)
    }
    fn interaction_attribution(
        &self,
    ) -> Option<peri_acp_types::interaction::InteractionAttribution> {
        MiddlewareState::interaction_attribution(self)
    }
    fn cwd(&self) -> &str {
        MiddlewareState::cwd(self)
    }
    fn messages(&self) -> &[BaseMessage] {
        MiddlewareState::messages(self)
    }
    fn current_step(&self) -> Option<usize> {
        Some(MiddlewareState::current_step(self))
    }
}

impl<T: MiddlewareState + ?Sized> MessageAppend for T {
    fn add_message(&mut self, message: BaseMessage) {
        MiddlewareState::add_message(self, message)
    }
}

impl<T: MiddlewareState + ?Sized> MessageReplace for T {
    fn replace_message(&mut self, message: BaseMessage) -> bool {
        MiddlewareState::replace_message(self, message)
    }
}

impl<T: MiddlewareState + ?Sized> QueueState for T {
    fn v2_producer(&self) -> ProducerQueue<'_> {
        MiddlewareState::v2_queue(self).producer()
    }
    fn enqueue_v2_message(&self, msg: QueuedMessage) {
        MiddlewareState::enqueue_v2_message(self, msg)
    }
}

impl<T: MiddlewareState + ?Sized> AfterToolsBatchState for T {
    fn enqueue_batch_feedback(
        &mut self,
        reminder: peri_acp_types::system_reminder::TrustedSystemReminder,
    ) {
        let message = match MiddlewareState::execution_binding(self) {
            Some(execution) => QueuedMessage::system_reminder(
                MessageKind::Defer,
                MessageSource::SystemInjected,
                reminder,
            )
            .with_policy(MessagePolicy::continue_current_run(execution)),
            // legacy/测试适配器没有执行绑定：退化为 EnsureProcessing（反馈仍然投递，
            // 不静默丢弃）；生产 v2 适配器始终返回 Some。
            None => QueuedMessage::system_reminder(
                MessageKind::Defer,
                MessageSource::SystemInjected,
                reminder,
            ),
        };
        MiddlewareState::enqueue_v2_message(self, message);
    }

    fn enqueue_stop_intent(
        &mut self,
        reminder: peri_acp_types::system_reminder::TrustedSystemReminder,
    ) {
        // 绑定产生停止意图的执行：旧 Stop 在 resume 后的新执行中按过期控制
        // 消息抑制；没有执行事实的 legacy 适配器保持 passive 原语义。
        let policy = match MiddlewareState::execution_binding(self) {
            Some(execution) => MessagePolicy::stop_current_run(execution),
            None => MessagePolicy::passive(),
        };
        MiddlewareState::enqueue_v2_message(
            self,
            QueuedMessage::system_reminder(
                MessageKind::Info,
                MessageSource::HookStopIntent,
                reminder,
            )
            .with_policy(policy),
        );
    }
}

impl<T: MiddlewareState> CatalogState for T {
    fn notifications(&self) -> Option<&dyn QueueState> {
        Some(self)
    }
    fn local_tools(&self) -> Option<&SharedToolMap> {
        MiddlewareState::local_tools(self)
    }
    fn tool_source(&self, name: &str) -> Option<crate::session::tool_catalog::ToolSource> {
        MiddlewareState::tool_source(self, name)
    }
    fn push_recall(&mut self, item: String) {
        MiddlewareState::push_recall(self, item)
    }
}

impl<T: MiddlewareState + ?Sized> InputBatchState for T {
    fn is_first(&self) -> bool {
        MiddlewareState::first_input_batch(self)
    }
    fn input_message_ids(&self) -> Option<&[MessageId]> {
        MiddlewareState::input_message_ids(self)
    }
}

impl<T: MiddlewareState + ?Sized> InputBatchAppend for T {
    fn append_input_message(&mut self, message: BaseMessage) {
        MiddlewareState::add_message(self, message)
    }
}

impl<T: StateView + InputBatchState + MessageReplace + InputBatchAppend + ?Sized> BeforeInputState
    for T
{
}
impl<T: MiddlewareState + ?Sized> BeforeToolState for T {}
impl<T: MiddlewareState + ?Sized> AfterToolState for T {}
impl<T: MiddlewareState + ?Sized> AfterAgentState for T {}

#[cfg(test)]
#[path = "capabilities_test.rs"]
mod tests;
