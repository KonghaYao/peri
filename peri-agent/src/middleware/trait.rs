use crate::middleware::capabilities as hook_state;
use async_trait::async_trait;

use crate::agent::react::AgentOutput;
use crate::agent::react::Reasoning;
use crate::agent::react::ToolCall;
use crate::agent::react::ToolResult;
use crate::error::AgentError;
use crate::error::AgentResult;
use crate::hitl::BatchItem;
use crate::middleware::prompt_sections::PromptSection;
use crate::tools::BaseTool;

/// 中间件 trait - 与 TypeScript AgentMiddleware 对齐（v2 扩展）
///
/// 所有钩子按生命周期使用 `capabilities` 中的窄接口，MiddlewareChain 不泛型，v2 stages 直接调用。
///
/// ## 生命周期钩子执行顺序
///
/// ── Session 级 ──
/// 1.  on_session_start       - Session 创建时
/// 17. on_session_end         - Session 销毁时
///
/// ── 用户输入 ──
/// 2.  on_user_prompt         - 用户提交 prompt 时
///
/// ── Agent 生命周期级 ──
/// 3.  before_agent           - Agent 开始执行前
///     before_input           - 每批用户输入进入 Compact 前；首批与初始化按链序交错
///     before_react_start     - 首批输入准备完成后、Compact 前的启动闸门
///
/// ── 每轮 ReAct 迭代 ──
/// 4.  before_model           - 每轮 LLM 调用前
/// 5.  after_model            - 每轮 LLM 调用后
/// 6.  before_tools_batch     - 批量工具调用前
/// 7.  before_tool            - 每次工具调用前
/// 8.  after_tool             - 每次工具调用后
///     on_tool_rejected       - 审批阶段被拒绝的调用（不执行，不触发 after_tool）
/// 9.  after_tools_batch      - 批量结果写入后
/// ── 每轮 ReAct 迭代 ──
///
/// 10. after_agent            - Agent 完成后
/// 11. on_turn_end            - 每轮 ReAct 结束时
///
/// ── Compact（before_model 之前的条件性步骤）──
/// 12. before_compact          - Compact 启动前
/// 13. after_compact           - Compact 完成后
///
/// ── 观测层 ──
/// 14. on_permission_request   - 权限审批请求时（只读）
/// 15. on_subagent_start       - SubAgent 启动时
/// 16. on_subagent_stop        - SubAgent 结束时
/// 17. on_notification         - 通知事件
///
/// ── 错误 ──
/// 18. on_error                - 发生错误时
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

    /// Agent 执行前调用
    /// 可用于初始化状态、注入上下文等
    async fn before_agent(&self, _state: &mut dyn hook_state::BeforeAgentState) -> AgentResult<()> {
        Ok(())
    }

    /// 每批 Receive 接纳用户输入后、Compact 前准备附件。
    /// 首批与 before_agent 按中间件顺序交错执行；后续批次不重复初始化。
    async fn before_input(&self, _state: &mut dyn hook_state::BeforeInputState) -> AgentResult<()> {
        Ok(())
    }

    /// 首次输入准备完成后、Compact 前的启动闸门。
    ///
    /// 默认 no-op；只有声明启动依赖的 middleware 实现。调用点在首批
    /// `before_agent` / `before_input` 之后、Compact 之前：返回 Err 时本次 loop
    /// 不进入 Compact / Reason / Act（`Interrupted` 仍按中断分类），已暂存的
    /// 候选随 state 丢弃。候选经 `StartupState` 传递，不落 middleware 内部字段。
    ///
    /// 与既有 `before_agent` 的软失败语义互不影响：初始化钩子的 Err 处理不变。
    async fn before_react_start(
        &self,
        _state: &mut dyn hook_state::StartupState,
    ) -> AgentResult<()> {
        Ok(())
    }

    /// 首轮用户 turn 的一次性受控通知（可选实现）。
    ///
    /// Executor 仅在首个模型可见 turn（history 为空且非 continuation/keepgoing）
    /// 的 Prompt 消息之前调用一次，收集所有中间件的非空文本并作为 Info 消息
    /// （`<system-reminder>` 包裹）先行入队——首轮 Receive 即消费，模型首轮
    /// 可见。
    ///
    /// 约定：文本应短小精炼（摘要级）；返回 `None` 表示无文本贡献。
    /// QueueState 也允许直接投递结构化 Info reminder（MCP 概览使用此路径），
    /// 因此实现若已入队，应返回 None，避免重复注入。
    async fn first_turn_reminder(
        &self,
        _state: &mut dyn hook_state::QueueState,
    ) -> AgentResult<Option<String>> {
        Ok(None)
    }

    /// 工具调用前调用
    /// 返回可能被修改的 ToolCall（用于参数注入、权限检查等）
    async fn before_tool(
        &self,
        _state: &mut dyn hook_state::BeforeToolState,
        tool_call: &ToolCall,
    ) -> AgentResult<ToolCall> {
        Ok(tool_call.clone())
    }

    /// 批量工具调用前处理（可选优化路径）
    ///
    /// 当中间件可对多个工具调用进行合并处理时（如 HITL 批量审批），
    /// 应覆盖此方法。默认实现回退到逐个调用 `before_tool`。
    ///
    /// 返回值必须与输入 `calls` 等长，并按顺序一一对应。`MiddlewareChain`
    /// 检测到长度不符时会 fail closed，拒绝本次仍未拒绝的调用并停止后续中间件。
    /// 错误按调用保留：`ToolRejected` 会结算为工具拒绝，其它错误由工具执行边界传播。
    async fn before_tools_batch(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        calls: &[ToolCall],
    ) -> Vec<AgentResult<ToolCall>> {
        let mut results = Vec::with_capacity(calls.len());
        for call in calls {
            results.push(self.before_tool(state, call).await);
        }
        results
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

    /// 工具调用在审批阶段被拒绝时调用：该调用不会执行，也不会触发 `after_tool`。
    ///
    /// `before_tool` 可能已为该调用暂存执行前状态（例如归因用的旧文件正文）；
    /// 中间件必须在这里按调用结算，不得把未发生的副作用计入结果。
    /// 同批其他调用的暂存与后续结算不受影响。
    async fn on_tool_rejected(
        &self,
        _state: &mut dyn hook_state::StateView,
        _tool_call: &ToolCall,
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
    /// working map；默认无副作用。不得在此执行一般性的 `before_agent` 初始化。
    async fn before_reason_catalog(
        &self,
        _state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        Ok(())
    }

    /// LLM 调用前调用（在每轮 ReAct 循环的 call_llm 之前）
    ///
    /// 可用于上下文压缩、token 预算检查等预处理操作。
    /// 默认空实现。
    async fn before_model(&self, _state: &mut dyn hook_state::BeforeModelState) -> AgentResult<()> {
        Ok(())
    }

    /// LLM 调用后调用（call_llm 返回后、工具分发或最终答案处理前）
    ///
    /// `reasoning` 包含模型的完整响应（思考文本、工具调用列表、最终答案）。
    /// 可用于响应后处理、token 累积校验、日志记录等。
    /// 默认空实现。
    async fn after_model(
        &self,
        _state: &mut dyn hook_state::StateView,
        _reasoning: &Reasoning,
    ) -> AgentResult<()> {
        Ok(())
    }

    /// Agent 执行后调用
    /// 返回可能被修改的 AgentOutput（用于后处理、格式化等）
    async fn after_agent(
        &self,
        _state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        Ok(output.clone())
    }

    /// 错误处理
    /// 可用于记录错误、触发告警等
    async fn on_error(
        &self,
        _state: &mut dyn hook_state::StateView,
        _error: &AgentError,
    ) -> AgentResult<()> {
        Ok(())
    }

    // ── 声明式 Prompt 贡献 ──

    /// 声明此中间件对 System Prompt 的文本贡献。
    ///
    /// 主 Agent bridge 在 `before_agent` 完成后构造每个 `ModelRequest` 时同步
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
    /// 本方法**不是** `prompt_contribution`（`before_agent` 后按模型请求读取）
    /// 的替代通道。
    ///
    /// 契约 4（运行时缺失防御）：未提供段落（默认空列表）或提供空内容 =
    /// 跳过渲染不 fail；DefaultSystemPromptMiddleware / LangMiddleware
    /// 演进后默认总是装配，除非显式关闭。
    #[must_use]
    fn prompt_sections(&self) -> Vec<PromptSection> {
        Vec::new()
    }

    // ── Session 生命周期 ──

    /// Session 创建时触发（`session/new` 完成后、ReAct 循环启动前）。
    ///
    /// 可用于初始化会话级状态、注册一次性资源等。
    async fn on_session_start(&self, _state: &mut dyn hook_state::StateView) -> AgentResult<()> {
        Ok(())
    }

    /// Session 销毁时触发。
    ///
    /// 可用于资源释放、孤儿 Agent 清理等。
    async fn on_session_end(&self, _state: &mut dyn hook_state::StateView) -> AgentResult<()> {
        Ok(())
    }

    // ── 用户输入 ──

    /// 用户提交 prompt 时触发。
    ///
    /// 可用于 prompt 预处理、意图识别、上下文注入等。
    async fn on_user_prompt(
        &self,
        _state: &mut dyn hook_state::StateView,
        _prompt: &str,
    ) -> AgentResult<()> {
        Ok(())
    }

    // ── Compact（before_model 之前的条件性步骤）──

    /// Compact 启动前触发（观测层）。
    ///
    /// 可用于外部监听压缩开始事件，不修改 State。
    async fn before_compact(&self, _state: &mut dyn hook_state::StateView) -> AgentResult<()> {
        Ok(())
    }

    /// Compact 完成后触发（观测层）。
    ///
    /// 可用于外部监听压缩结束事件、验证压缩结果等。
    async fn after_compact(&self, _state: &mut dyn hook_state::StateView) -> AgentResult<()> {
        Ok(())
    }

    /// 基于指定冻结快照生成请求期提示词贡献。
    ///
    /// 链路在 Full 提交后的快照刷新成功时以新快照调用；默认回落普通
    /// `prompt_contribution`，由消费冻结输入的中间件覆盖（如项目指令与 skills 摘要）。
    fn frozen_contribution(
        &self,
        _snapshot: &crate::session::exec::executor::FrozenSessionData,
    ) -> Option<String> {
        self.prompt_contribution()
    }

    // ── 权限审批（观测层）──

    /// 权限审批请求时触发（观测层，只读）。
    ///
    /// 可用于审计日志、审批遥测上报等。
    async fn on_permission_request(
        &self,
        _state: &mut dyn hook_state::StateView,
        _request: &BatchItem,
    ) -> AgentResult<()> {
        Ok(())
    }

    // ── SubAgent 生命周期 ──

    /// SubAgent 启动时触发（观测层）。
    ///
    /// 可用于子 Agent 生命周期追踪、资源分配等。
    async fn on_subagent_start(
        &self,
        _state: &mut dyn hook_state::StateView,
        _agent_id: &str,
        _name: &str,
    ) -> AgentResult<()> {
        Ok(())
    }

    /// SubAgent 结束时触发（观测层）。
    ///
    /// `reason` 描述子 Agent 的退出原因（正常完成/错误/中断等）。
    async fn on_subagent_stop(
        &self,
        _state: &mut dyn hook_state::StateView,
        _agent_id: &str,
        _reason: &str,
    ) -> AgentResult<()> {
        Ok(())
    }

    // ── Turn 结束 ──

    /// 每轮 ReAct 迭代结束时触发（在 `after_agent` 之后）。
    ///
    /// 可用于 turn 边界标记、Langfuse 遥测上报等。
    async fn on_turn_end(&self, _state: &mut dyn hook_state::StateView) -> AgentResult<()> {
        Ok(())
    }

    // ── 通知 ──

    /// 通知事件触发（外部通知、系统消息等）。
    ///
    /// 可用于将外部事件桥接到 Agent 上下文。
    async fn on_notification(
        &self,
        _state: &mut dyn hook_state::StateView,
        _message: &str,
    ) -> AgentResult<()> {
        Ok(())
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
