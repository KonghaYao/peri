use crate::middleware::capabilities as hook_state;
use async_trait::async_trait;

use crate::agent::react::AgentOutput;
use crate::agent::react::ToolCall;
use crate::agent::react::ToolResult;
use crate::error::AgentResult;
use crate::middleware::prompt_sections::PromptSection;
use crate::tools::BaseTool;

/// 声明工具、提示词与必需依赖。只有六个异步阶段回调。
#[async_trait]
pub trait Middleware: Send + Sync {
    /// 中间件名称（用于日志和调试）
    #[must_use]
    fn name(&self) -> &str;

    /// 声明此中间件提供的工具列表（根据工作目录动态生成）
    ///
    /// 默认返回空列表（无工具的中间件无需实现）。
    /// v2 stages 在 `build_stage_context` 入口自动收集所有中间件的工具并合并到 `shared_tools`。
    #[must_use]
    fn collect_tools(&self, _cwd: &str) -> Vec<Box<dyn BaseTool>> {
        vec![]
    }

    /// 系统 MCP 是执行所需的依赖，独立于输入准备的成功或软失败。
    fn system_mcp(&self) -> Option<&dyn hook_state::SystemMcp> {
        None
    }

    /// 目录构造时为元工具填充预算估算所需的描述。
    fn initial_tool_descriptions(&self, _tools: &crate::agent::stages::SharedToolMap) {}

    /// 执行前基线只能针对已获准的调用采集。
    fn needs_approved_batch(&self) -> bool {
        false
    }

    /// 首次准备即使没有用户输入也会运行，此后仅处理本批输入。
    async fn before_input(&self, _state: &mut dyn hook_state::BeforeInputState) -> AgentResult<()> {
        Ok(())
    }

    /// 批量审批与获准项准备。审批只决定单项是否允许执行。
    /// 返回值必须与输入 `calls` 等长，并按顺序一一对应。`MiddlewareChain`
    /// 检测到长度不符时会 fail closed，拒绝本次仍未拒绝的调用并停止后续中间件。
    /// 错误按调用保留：`ToolRejected` 会结算为工具拒绝，其它错误由工具执行边界传播。
    async fn before_tools_batch(
        &self,
        _state: &mut dyn hook_state::BeforeToolState,
        calls: &[ToolCall],
    ) -> Vec<AgentResult<ToolCall>> {
        calls.iter().cloned().map(Ok).collect()
    }

    /// 工具调用后调用
    /// 可用于日志记录、结果转换等
    async fn after_tool(
        &self,
        _state: &mut dyn hook_state::AfterToolState,
        _tool_call: &ToolCall,
        _result: &ToolResult,
    ) -> AgentResult<()> {
        Ok(())
    }

    /// 一批并行工具调用全部写入 state 后触发（每个 batch 一次）。
    /// 可用于聚合检查、批量日志等。
    ///
    /// 工具结果已提交：本钩子只能经窄反馈能力回注有界反馈或停止意图
    /// （[`hook_state::AfterToolsBatchState`]），不能追加/替换 transcript，
    /// 也不能把已执行的工具伪装成拒绝。
    async fn after_tools_batch(
        &self,
        _state: &mut dyn hook_state::AfterToolsBatchState,
        _results: &[(ToolCall, ToolResult)],
    ) -> AgentResult<()> {
        Ok(())
    }

    /// Reason 边界工具目录刷新后调用。
    ///
    /// 仅用于把依赖工具目录的 request-local middleware 视图重绑到当前
    /// working map；默认无副作用。不得在此执行一般性的 `before_reason_catalog` 初始化。
    async fn before_reason_catalog(
        &self,
        _state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        Ok(())
    }

    /// Agent 执行后调用
    /// 仅接收提醒标记，已提交回答不可改写。
    async fn after_agent(
        &self,
        _state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        Ok(output.clone())
    }

    // ── 声明式 Prompt 贡献 ──

    /// 声明此中间件对 System Prompt 的文本贡献。
    ///
    /// 主 Agent bridge 在 `before_reason_catalog` 完成后构造每个 `ModelRequest` 时同步
    /// 收集一次所有中间件的当前贡献，request-local 拼接到 frozen base prompt 之后。
    /// 不再通过 `prepend_message` 注入——保持 prompt cache 前缀稳定。
    fn prompt_contribution(&self) -> Option<String> {
        None
    }

    // ── 段落持有（波 4 演进基础设施，设计 §3.1.1 拆分持有契约 2/4）──

    /// 声明此中间件持有的系统提示词段落（内容载体）。
    ///
    /// 语义边界（设计 §3.5）：middleware 仅作内容载体——段落渲染仍走
    /// `PromptTemplate` 段落装配渲染（按位置属性 + 段内序号 + gate），
    /// 本方法**不是** `prompt_contribution`（`before_reason_catalog` 后按模型请求读取）
    /// 的替代通道。
    ///
    /// 契约 4（运行时缺失防御）：未提供段落（默认空列表）或提供空内容 =
    /// 跳过渲染不 fail；DefaultSystemPromptMiddleware / LangMiddleware
    /// 演进后默认总是装配，除非显式关闭。
    #[must_use]
    fn prompt_sections(&self) -> Vec<PromptSection> {
        Vec::new()
    }

    /// 基于指定冻结快照生成请求期提示词贡献。
    ///
    /// 链路在异步摘要发布后的快照刷新成功时以新快照调用；默认回落普通
    /// `prompt_contribution`，由消费冻结输入的中间件覆盖（如项目指令与 skills 摘要）。
    fn frozen_contribution(
        &self,
        _snapshot: &crate::session::exec::executor::FrozenSessionData,
    ) -> Option<String> {
        self.prompt_contribution()
    }
}

/// 空中间件 - 所有钩子均为 no-op，用于测试或占位
#[derive(Debug)]
pub struct NoopMiddleware {
    name: String,
}

impl NoopMiddleware {
    #[must_use]
    pub fn new(name: impl Into<String>) -> Self {
        Self { name: name.into() }
    }
}

#[async_trait]
impl Middleware for NoopMiddleware {
    fn name(&self) -> &str {
        &self.name
    }
}
