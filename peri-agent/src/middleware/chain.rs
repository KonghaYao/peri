use crate::agent::react::AgentOutput;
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
    /// `prompt_contribution`（`before_reason_catalog` 后按模型请求读取）的收集通道。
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

    pub async fn run_before_input(
        &self,
        state: &mut dyn hook_state::BeforeInputState,
    ) -> AgentResult<()> {
        for middleware in &self.middlewares {
            middleware.before_input(state).await?;
        }
        Ok(())
    }

    pub fn system_mcp(&self) -> AgentResult<Option<&dyn hook_state::SystemMcp>> {
        let mut sources = self.middlewares.iter().filter_map(|m| m.system_mcp());
        let source = sources.next();
        if sources.next().is_some() {
            return Err(AgentError::MiddlewareError {
                middleware: "McpMiddleware".into(),
                reason: "System MCP 启动失败：重复的准入来源".into(),
            });
        }
        Ok(source)
    }

    pub(crate) fn initial_tool_descriptions(&self, tools: &crate::agent::stages::SharedToolMap) {
        for middleware in &self.middlewares {
            middleware.initial_tool_descriptions(tools);
        }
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

    /// 每个结果按顺序对应一个尚未拒绝的调用。若返回数量不符，本轮所有尚未拒绝
    /// 的调用都变为 `MiddlewareError`，且后续中间件不再执行；此前的拒绝或错误保留。
    /// 对数量匹配的返回，错误仍按单个调用传播，后续中间件只处理保持成功的调用。
    pub async fn run_before_tools_batch(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        calls: Vec<ToolCall>,
    ) -> Vec<AgentResult<ToolCall>> {
        let mut results: Vec<AgentResult<ToolCall>> = calls.into_iter().map(Ok).collect();

        // 先让所有审批者决定，再把存活项交给基线采集者，与链注册顺序无关。
        let approvals = self
            .middlewares
            .iter()
            .filter(|m| !m.needs_approved_batch());
        let preparation = self.middlewares.iter().filter(|m| m.needs_approved_batch());
        for middleware in approvals.chain(preparation) {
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

            // 拒绝改写 ID / 目标或调换调用，避免错配审批或读取被拒调用的文件。
            for (current, next) in results.iter_mut().filter(|r| r.is_ok()).zip(batch_results) {
                if let (Ok(prior), Ok(updated)) = (&*current, &next) {
                    if prior.id != updated.id || prior.name != updated.name {
                        *current = Err(AgentError::ToolRejected {
                            tool: prior.name.clone(),
                            reason: "middleware cannot modify tool call id or name".to_string(),
                            cause: peri_acp_types::error::ToolRejectionCause::PolicyDenied,
                        });
                        continue;
                    }
                }
                *current = next;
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

    /// 只向后传递提醒的去重标记，回答、调用和计数以 Act 提交值为准。
    pub async fn run_after_agent(
        &self,
        state: &mut dyn hook_state::AfterAgentState,
        output: AgentOutput,
    ) -> AgentResult<AgentOutput> {
        let mut current = output;
        for middleware in &self.middlewares {
            let contribution = middleware.after_agent(state, &current).await?;
            if current.block_continue.is_none() {
                current.block_continue = contribution.block_continue;
            }
        }
        Ok(current)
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

    pub async fn refresh_frozen_snapshot(&self) {
        if let Some(refresh) = &self.refresh {
            if let Some(snapshot) = refresh.run().await {
                self.refreshed.set(snapshot);
            }
        }
    }

    // ── 声明式 Prompt 贡献 ──

    /// 收集所有中间件当前的 prompt_contribution，非空贡献以空行（`\n\n`）连接。
    ///
    /// 主 Agent bridge 在 `before_reason_catalog` 后构造每个 `ModelRequest` 时调用一次；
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
#[path = "chain_prompt_test.rs"]
mod prompt_tests;

impl Debug for MiddlewareChain {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("MiddlewareChain")
            .field("middlewares_len", &self.middlewares.len())
            .finish_non_exhaustive()
    }
}
