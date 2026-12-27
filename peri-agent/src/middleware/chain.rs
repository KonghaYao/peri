use crate::agent::react::AgentOutput;
use crate::agent::react::Reasoning;
use crate::agent::react::ToolCall;
use crate::agent::react::ToolResult;
use crate::error::AgentError;
use crate::error::AgentResult;
use crate::middleware::capabilities as hook_state;
use crate::middleware::prompt_sections::PromptSection;
use crate::middleware::r#trait::Middleware;
use crate::tools::BaseTool;
use peri_model::prompt_cache::SYSTEM_PROMPT_DYNAMIC_BOUNDARY;
use std::fmt::{self, Debug, Formatter};

/// 动态 prompt 贡献的准入错误（M1）：带来源 middleware 名，调用方可定位。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PromptContributionError {
    /// 贡献正文含 reserved cache boundary token——继续拼接会产生歧义请求
    /// （重复控制字），必须在组合边界显式失败而不是剥离内容。
    #[error("middleware '{middleware}' 的 prompt_contribution 含 reserved cache boundary token")]
    ReservedBoundaryToken { middleware: String },
}

impl PromptContributionError {
    /// 贡献来源 middleware 名（结构化诊断字段）。
    #[must_use]
    pub fn middleware(&self) -> &str {
        match self {
            Self::ReservedBoundaryToken { middleware } => middleware,
        }
    }
}

/// 中间件链 - 按顺序执行所有中间件
///
/// 所有 `run_*` 方法按生命周期接收对应的窄能力接口，MiddlewareChain 不泛型，
/// v2 stages 可以直接持有 `MiddlewareChain` 而无需泛型参数。
pub struct MiddlewareChain {
    refresh: Option<crate::session::exec::executor::FrozenRefresh>,
    refreshed: crate::session::exec::executor::LiveFrozenSnapshot,
    middlewares: Vec<Box<dyn Middleware>>,
}

impl MiddlewareChain {
    #[must_use]
    pub fn new() -> Self {
        Self {
            refresh: None,
            refreshed: Default::default(),
            middlewares: Vec::new(),
        }
    }

    /// 添加中间件（追加到链尾）
    pub fn add(&mut self, middleware: Box<dyn Middleware>) {
        self.middlewares.push(middleware);
    }

    /// 中间件数量
    #[must_use]
    pub fn len(&self) -> usize {
        self.middlewares.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.middlewares.is_empty()
    }

    /// 获取所有中间件名称
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.middlewares.iter().map(|m| m.name()).collect()
    }

    /// 收集所有中间件提供的工具（按注册顺序，后注册的同名工具覆盖先注册的）
    #[must_use]
    pub fn collect_tools(&self, cwd: &str) -> Vec<Box<dyn BaseTool>> {
        self.middlewares
            .iter()
            .flat_map(|m| m.collect_tools(cwd))
            .collect()
    }

    /// 装配期段落收集（设计 §3.1.1 拆分持有契约 2）：收集链上全部 middleware
    /// 持有的系统提示词段落。
    ///
    /// 语义边界（设计 §3.5）：middleware 仅作内容载体——收集结果由渲染面
    /// （`PromptTemplate`）按"位置属性 + 段内序号"排序装配，**不依赖
    /// middleware 链序**（blueprint 会变，链序不可作顺序契约）；本方法不是
    /// `prompt_contribution`（`before_agent` 后按模型请求读取）的收集通道。
    ///
    /// 契约 3（gate 原子迁移）：收集到的段落即持有者已装配（gate 开启）；
    /// 契约 4（运行时缺失防御）：middleware 未提供段落（默认空）不 fail。
    #[must_use]
    pub fn collect_prompt_sections(&self) -> Vec<PromptSection> {
        self.middlewares
            .iter()
            .flat_map(|m| m.prompt_sections())
            .collect()
    }

    /// 首批按中间件顺序执行初始化与输入准备，后续初始化可见前面的附件转换。
    pub async fn run_before_agent(
        &self,
        state: &mut dyn hook_state::BeforeAgentState,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.before_agent(state).await?;
            middleware.before_input(state).await?;
        }
        Ok(())
    }

    /// 后续输入批次仅执行输入准备，不重复 Agent 初始化。
    pub async fn run_before_input(
        &self,
        state: &mut dyn hook_state::BeforeInputState,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.before_input(state).await?;
        }
        Ok(())
    }

    /// 顺序执行启动闸门钩子（首批输入准备完成后、Compact 前）。
    ///
    /// 遇错即停——后续 middleware 不执行，错误向上传播，调用方据此阻止进入
    /// Compact / Reason / Act。执行前先登记当前 middleware 名称，供候选归属。
    pub async fn run_before_react_start(
        &self,
        state: &mut dyn hook_state::StartupState,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            state.set_active_middleware(middleware.name());
            middleware.before_react_start(state).await?;
        }
        Ok(())
    }

    /// 顺序执行 Reason 工具目录刷新钩子。
    pub async fn run_before_reason_catalog(
        &self,
        state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.before_reason_catalog(state).await?;
        }
        Ok(())
    }

    /// 顺序执行 before_tool 钩子（每个中间件可修改 tool_call）
    pub async fn run_before_tool(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        tool_call: ToolCall,
    ) -> AgentResult<ToolCall> {
        let mut current = tool_call;
        for middleware in &self.middlewares {
            current = middleware.before_tool(state, &current).await?;
        }
        Ok(current)
    }

    /// 批量执行 before_tool 钩子（优化路径）
    ///
    /// 对每个中间件依次调用其 `before_tools_batch` 方法。
    /// 中间件的 batch 实现可将多个 tool call 合并处理（如 HITL 批量审批）。
    /// 当所有中间件都使用默认逐条实现时，效果等同于逐个调用 `run_before_tool`。
    ///
    /// 每个结果按顺序对应一个尚未拒绝的调用。若返回数量不符，本轮所有尚未拒绝
    /// 的调用都变为 `MiddlewareError`，且后续中间件不再执行；此前的拒绝或错误保留。
    /// 对数量匹配的返回，错误仍按单个调用传播，后续中间件只处理保持成功的调用。
    pub async fn run_before_tools_batch(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        calls: Vec<ToolCall>,
    ) -> Vec<AgentResult<ToolCall>> {
        let mut results: Vec<AgentResult<ToolCall>> = calls.into_iter().map(Ok).collect();

        for middleware in &self.middlewares {
            let current_calls: Vec<ToolCall> = results
                .iter()
                .filter_map(|r| r.as_ref().ok().cloned())
                .collect();
            if current_calls.is_empty() {
                break;
            }

            let batch_results = middleware.before_tools_batch(state, &current_calls).await;

            if batch_results.len() != current_calls.len() {
                let reason = format!(
                    "before_tools_batch returned {} results for {} calls",
                    batch_results.len(),
                    current_calls.len()
                );
                tracing::error!(
                    middleware = middleware.name(),
                    expected = current_calls.len(),
                    actual = batch_results.len(),
                    "middleware returned an invalid batch result count"
                );
                let result_items = results.iter_mut().filter(|result| result.is_ok());
                for result in result_items {
                    *result = Err(AgentError::MiddlewareError {
                        middleware: middleware.name().to_string(),
                        reason: reason.clone(),
                    });
                }
                break;
            }

            // 将 batch 结果按位置回写（消费结果，避免 AgentError::Clone 要求）
            let mut batch_iter = batch_results.into_iter();
            for result in results.iter_mut() {
                if result.is_ok() {
                    *result = batch_iter
                        .next()
                        .expect("batch result count was validated above");
                }
            }
        }

        results
    }

    /// 顺序执行 after_tool 钩子
    pub async fn run_after_tool(
        &self,
        state: &mut dyn hook_state::AfterToolState,
        tool_call: &ToolCall,
        result: &ToolResult,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.after_tool(state, tool_call, result).await?;
        }
        Ok(())
    }

    /// 顺序通知 `on_tool_rejected` 钩子。
    ///
    /// 审批阶段拒绝的调用不会执行，也不会触发 `after_tool`；该钩子是 `before_tool`
    /// 暂存状态的唯一结算点。单个中间件失败不阻止后续中间件结算，返回首个错误
    /// 供调用方记录（拒绝结果本身不变）。
    pub async fn run_tool_rejected(
        &self,
        state: &mut dyn hook_state::StateView,
        tool_call: &ToolCall,
    ) -> AgentResult<()> {
        let mut first_error: Option<AgentError> = None;
        for middleware in &self.middlewares {
            if let Err(error) = middleware.on_tool_rejected(state, tool_call).await {
                tracing::warn!(
                    middleware = middleware.name(),
                    error = %error,
                    "middleware failed to settle a rejected tool call"
                );
                first_error.get_or_insert(error);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    /// 顺序执行 after_tools_batch 钩子
    ///
    /// 在一批并行工具调用全部完成并写入 state 后触发。
    /// 每个中间件按注册顺序依次执行，遇错即停。
    pub async fn run_after_tools_batch(
        &self,
        state: &mut dyn hook_state::AfterToolsBatchState,
        results: &[(ToolCall, ToolResult)],
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.after_tools_batch(state, results).await?;
        }
        Ok(())
    }

    /// 顺序执行 before_model 钩子
    ///
    /// 在每个 ReAct step 的 LLM 调用前执行。
    /// 遇错即停——后续中间件不执行，错误向上传播。
    pub async fn run_before_model(
        &self,
        state: &mut dyn hook_state::BeforeModelState,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.before_model(state).await?;
        }
        Ok(())
    }

    /// 顺序执行 after_model 钩子
    ///
    /// 在 LLM 调用返回后、工具分发或最终答案处理前执行。
    /// 传入完整的 `Reasoning`（思考文本、工具调用、最终答案）供中间件检查。
    /// 遇错即停。
    pub async fn run_after_model(
        &self,
        state: &mut dyn hook_state::StateView,
        reasoning: &Reasoning,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.after_model(state, reasoning).await?;
        }
        Ok(())
    }

    /// 顺序执行 after_agent 钩子（每个中间件可修改 output）
    pub async fn run_after_agent(
        &self,
        state: &mut dyn hook_state::AfterAgentState,
        output: AgentOutput,
    ) -> AgentResult<AgentOutput> {
        let mut current = output;
        for middleware in &self.middlewares {
            current = middleware.after_agent(state, &current).await?;
        }
        Ok(current)
    }

    /// 顺序执行 on_error 钩子
    pub async fn run_on_error(
        &self,
        state: &mut dyn hook_state::StateView,
        error: &crate::error::AgentError,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_error(state, error).await?;
        }
        Ok(())
    }

    // ── Session 生命周期 ──

    /// 顺序执行 on_session_start 钩子
    pub async fn run_on_session_start(
        &self,
        state: &mut dyn hook_state::StateView,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_session_start(state).await?;
        }
        Ok(())
    }

    /// 顺序执行 on_session_end 钩子
    pub async fn run_on_session_end(
        &self,
        state: &mut dyn hook_state::StateView,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_session_end(state).await?;
        }
        Ok(())
    }

    // ── 用户输入 ──

    /// 顺序执行 on_user_prompt 钩子
    pub async fn run_on_user_prompt(
        &self,
        state: &mut dyn hook_state::StateView,
        prompt: &str,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_user_prompt(state, prompt).await?;
        }
        Ok(())
    }

    /// 顺序收集 first_turn_reminder 钩子的非空贡献（首轮用户 turn 一次性通知）。
    ///
    /// 顺序执行所有中间件；任一返回 Err 即中断（与其余 run_* 一致）。
    /// 返回按链序收集的非空文本列表（`None`/空串跳过）。
    pub async fn run_first_turn_reminders(
        &self,
        state: &mut dyn hook_state::QueueState,
    ) -> AgentResult<Vec<String>> {
        let mut out = Vec::new();
        for middleware in &self.middlewares {
            if let Some(text) = middleware.first_turn_reminder(state).await? {
                if !text.trim().is_empty() {
                    out.push(text);
                }
            }
        }
        Ok(out)
    }

    // ── Compact ──

    /// 顺序执行 before_compact 钩子
    pub async fn run_before_compact(
        &self,
        state: &mut dyn hook_state::StateView,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.before_compact(state).await?;
        }
        Ok(())
    }

    /// 顺序执行 after_compact 钩子
    pub async fn run_after_compact(
        &self,
        state: &mut dyn hook_state::StateView,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.after_compact(state).await?;
        }
        Ok(())
    }

    pub(crate) fn bind_frozen_refresh(
        &mut self,
        refresh: Option<crate::session::exec::executor::FrozenRefresh>,
    ) {
        self.refresh = refresh;
    }

    /// 绑定当前 turn 的共享热态句柄；刷新成功后写入供桥、Session 与派生入口读取。
    pub(crate) fn bind_live_frozen(
        &mut self,
        live: crate::session::exec::executor::LiveFrozenSnapshot,
    ) {
        self.refreshed = live;
    }

    pub(crate) fn live_snapshot(&self) -> crate::session::exec::executor::LiveFrozenSnapshot {
        self.refreshed.clone()
    }

    pub(crate) fn refreshed(&self) -> Option<crate::session::exec::executor::FrozenSessionData> {
        self.refreshed.get()
    }

    pub async fn run_after_applied_full_compact(&self) {
        if let Some(refresh) = &self.refresh {
            if let Some(snapshot) = refresh.run().await {
                self.refreshed.set(snapshot);
            }
        }
    }

    // ── 权限审批 ──

    /// 顺序执行 on_permission_request 钩子（观测层）
    pub async fn run_on_permission_request(
        &self,
        state: &mut dyn hook_state::StateView,
        request: &crate::hitl::BatchItem,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_permission_request(state, request).await?;
        }
        Ok(())
    }

    // ── SubAgent 生命周期 ──

    /// 顺序执行 on_subagent_start 钩子（观测层）
    pub async fn run_on_subagent_start(
        &self,
        state: &mut dyn hook_state::StateView,
        agent_id: &str,
        name: &str,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_subagent_start(state, agent_id, name).await?;
        }
        Ok(())
    }

    /// 顺序执行 on_subagent_stop 钩子（观测层）
    pub async fn run_on_subagent_stop(
        &self,
        state: &mut dyn hook_state::StateView,
        agent_id: &str,
        reason: &str,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_subagent_stop(state, agent_id, reason).await?;
        }
        Ok(())
    }

    // ── Turn 结束 ──

    /// 顺序执行 on_turn_end 钩子
    pub async fn run_on_turn_end(&self, state: &mut dyn hook_state::StateView) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_turn_end(state).await?;
        }
        Ok(())
    }

    // ── 通知 ──

    /// 顺序执行 on_notification 钩子
    pub async fn run_on_notification(
        &self,
        state: &mut dyn hook_state::StateView,
        message: &str,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.on_notification(state, message).await?;
        }
        Ok(())
    }

    // ── 声明式 Prompt 贡献 ──

    /// 收集所有中间件当前的 prompt_contribution，非空贡献以空行（`\n\n`）连接。
    ///
    /// 主 Agent bridge 在 `before_agent` 后构造每个 `ModelRequest` 时调用一次；
    /// 只有返回 `Some` 的中间件会被包含。分隔符由本收集器统一负责——调用方不再
    /// 补分隔符，也不手工复制组合算法（M1 单一权威）。
    ///
    /// 校验（M1）：贡献正文不得含 reserved cache boundary token
    /// （[`SYSTEM_PROMPT_DYNAMIC_BOUNDARY`]）；非法贡献返回带来源
    /// （middleware 名）的错误，由 provider 边界显式失败——不静默剥离内容，
    /// 也不继续构造歧义请求（provider 侧重复 marker 的 fail-closed 缓存关闭
    /// 防线保持不变）。
    pub fn collect_prompt_contributions(&self) -> Result<String, PromptContributionError> {
        let refreshed = self.refreshed.get();
        self.collect_with_snapshot(refreshed.as_ref())
    }

    pub(crate) fn collect_with_snapshot(
        &self,
        snapshot: Option<&crate::session::exec::executor::FrozenSessionData>,
    ) -> Result<String, PromptContributionError> {
        let mut collected = String::new();
        for middleware in &self.middlewares {
            let contribution = match snapshot {
                Some(snapshot) => middleware.frozen_contribution(snapshot),
                None => middleware.prompt_contribution(),
            };
            let Some(contribution) = contribution else {
                continue;
            };
            if contribution.is_empty() {
                continue;
            }
            if contribution.contains(SYSTEM_PROMPT_DYNAMIC_BOUNDARY) {
                return Err(PromptContributionError::ReservedBoundaryToken {
                    middleware: middleware.name().to_string(),
                });
            }
            if !collected.is_empty() {
                collected.push_str("\n\n");
            }
            collected.push_str(&contribution);
        }
        Ok(collected)
    }
}

impl Default for MiddlewareChain {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[path = "chain_test.rs"]
mod tests;

#[cfg(test)]
#[path = "chain_model_test.rs"]
mod model_tests;

#[cfg(test)]
#[path = "chain_prompt_test.rs"]
mod prompt_tests;

#[cfg(test)]
#[path = "chain_reminder_test.rs"]
mod reminder_tests;

impl Debug for MiddlewareChain {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MiddlewareChain")
            .field("middlewares_len", &self.middlewares.len())
            .finish_non_exhaustive()
    }
}
