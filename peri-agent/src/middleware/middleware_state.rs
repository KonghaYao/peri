//! MiddlewareState — AgentContext / TestAgentState 的底层状态适配接口
//!
//! hook 通过 capabilities 中的窄接口访问状态，不接收整个适配器接口。
//!
//! ## 与 `TestAgentState` 的关系
//!
//! - `TestAgentState` 提供 legacy/test 适配，`AgentContext` 提供生产 v2 适配
//! - middleware_runner 通过此 trait 桥接 v2 stages ↔ middleware 钩子

#[cfg(any(test, feature = "test-support"))]
use crate::agent::state::TestAgentState;
use crate::messages::BaseMessage;
use crate::messages::MessageId;

/// 状态适配器的真实操作集合；不直接作为 hook 参数。
///
/// object-safe：无 `Clone`/`'static` 约束、无泛型方法（`impl Into<String>` 改为 `String`）。
/// 各生命周期的公开能力由 `capabilities` 组合，适配器不持有新的 owner。
pub trait MiddlewareState: Send + Sync {
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
        None
    }

    /// 本 state 代表的 canonical session 身份（与 `execution_binding` 同源）。
    ///
    /// 默认 `None`（legacy / 测试适配器）：交互归属因此无法铸造，需要归属的
    /// middleware 必须显式拒绝；生产 v2 适配器（`AgentContext`）与调用期窄状态
    /// 从 `StageContext` / `InvocationContext` 投影真实值。
    fn session_id(&self) -> Option<&str> {
        None
    }

    /// 本次执行的交互归属事实（与 `session_id` / `execution_binding` 同源）。
    ///
    /// 默认 `None`（legacy / 测试适配器）：需要交互归属的 middleware 必须显式
    /// 拒绝；生产 v2 适配器（`AgentContext`）从 `StageContext` 的 turn 事实投影，
    /// 调用期窄状态从 `InvocationContext` 投影。
    fn interaction_attribution(
        &self,
    ) -> Option<peri_acp_types::interaction::InteractionAttribution> {
        None
    }

    #[must_use]
    fn cwd(&self) -> &str;

    #[must_use]
    fn messages(&self) -> &[BaseMessage];
    /// 本次输入准备的用户消息身份；legacy/test 适配器没有批次信息。
    fn first_input_batch(&self) -> bool {
        true
    }

    fn input_message_ids(&self) -> Option<&[MessageId]> {
        None
    }
    fn add_message(&mut self, message: BaseMessage);
    /// 按稳定 MessageId 替换已有可见消息，保持消息顺序和数量。
    ///
    /// 返回 false 表示 ID 不在当前视图，不插入新消息。生产 v2 在
    /// `before_input` 链结束后（包括 Err）将替换同步至 transcript；
    /// 该操作用于输入附件转换，不支持 Vec 增删/重排。
    #[must_use]
    fn replace_message(&mut self, message: BaseMessage) -> bool;

    #[must_use]
    fn current_step(&self) -> usize;

    fn push_recall(&mut self, item: String);
    #[must_use]
    fn drain_recall(&mut self) -> Vec<String>;

    /// 返回共享的 v2 MessageQueue 引用（用于 goal steering / stop-hook feedback 等异步注入）
    ///
    /// 实现者必须返回**同一个** session 级实例（不能每次新建）。
    /// middleware push 的消息（Info / Defer）由 Receive 阶段统一消费。
    #[must_use]
    fn v2_queue(&self) -> &crate::session::MessageQueue;

    /// 与 Receive 的后台等待事实同源；legacy/test 无后台执行时默认 false。
    #[must_use]
    fn has_active_background_tasks(&self) -> bool {
        false
    }

    /// 发布到同一会话 mailbox，由消息类型统一决定唤醒。
    fn enqueue_v2_message(&self, msg: crate::session::QueuedMessage) {
        crate::session::queue::enqueue_detached(self.v2_queue().producer(), msg);
    }

    /// 返回当前 turn 的本地工具视图（stage_builder 每 turn 构建，含当前链
    /// 全部工具，包括 deferred tools）。
    ///
    /// 默认 `None`（v1 路径 / 测试）；v2 实现（`AgentContext`）返回
    /// `Some(&StageContext.runtime.tools)`。背景：宿主级 `shared_tools`
    /// 生产路径写入点归零后恒为空表（`MIDDLEWARE_TOOL_NAMES` 注释），
    /// `ToolSearchMiddleware` 等消费方必须经此读取本地视图，否则 deferred
    /// tool 索引无法从当前会话构建。
    fn local_tools(&self) -> Option<&crate::agent::stages::SharedToolMap> {
        None
    }
    fn tool_source(&self, _name: &str) -> Option<crate::session::tool_catalog::ToolSource> {
        None
    }
}

/// `TestAgentState` 的 MiddlewareState 适配；自身完整状态 API 不经 hook 暴露。
///
/// 通过显式 `TestAgentState::method(self, ...)` 调用避免与 `MiddlewareState` 自身方法递归。
/// `String` 参数满足 `TestAgentState` 的 `impl Into<String>` 约束（`String: Into<String>`）。
#[cfg(any(test, feature = "test-support"))]
impl MiddlewareState for TestAgentState {
    fn execution_binding(&self) -> Option<peri_acp_types::session::ExecutionBinding> {
        TestAgentState::declared_execution_binding(self)
    }

    fn session_id(&self) -> Option<&str> {
        TestAgentState::declared_session_id(self)
    }

    /// legacy / 测试适配器：显式声明的 turn 身份投影为模型归属
    ///（`TestAgentState::with_turn_identity`）。声明缺失 ⇒ `None`（fail-closed），
    /// 不从 `current_step` 之类的非身份字段拼装。
    fn interaction_attribution(
        &self,
    ) -> Option<peri_acp_types::interaction::InteractionAttribution> {
        let session_id = TestAgentState::declared_session_id(self)?;
        let binding = TestAgentState::declared_execution_binding(self)?;
        Some(peri_acp_types::interaction::InteractionAttribution::model_turn(session_id, binding))
    }

    fn cwd(&self) -> &str {
        TestAgentState::cwd(self)
    }

    fn messages(&self) -> &[BaseMessage] {
        TestAgentState::messages(self)
    }

    fn add_message(&mut self, message: BaseMessage) {
        TestAgentState::add_message(self, message);
    }

    fn replace_message(&mut self, message: BaseMessage) -> bool {
        let Some(existing) = TestAgentState::messages_mut(self)
            .iter_mut()
            .find(|existing| existing.id() == message.id())
        else {
            return false;
        };
        *existing = message;
        true
    }

    fn current_step(&self) -> usize {
        TestAgentState::current_step(self)
    }

    fn push_recall(&mut self, item: String) {
        TestAgentState::push_recall(self, item);
    }

    fn drain_recall(&mut self) -> Vec<String> {
        TestAgentState::drain_recall(self)
    }

    fn v2_queue(&self) -> &crate::session::MessageQueue {
        TestAgentState::v2_queue(self)
    }
}
