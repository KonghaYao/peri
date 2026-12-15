//! `CoordinatorMiddleware`：会话级模式开关、工具面收缩与分派规则提示。
//!
//! 该槽位必须最后装配：`before_reason_catalog` 在 ToolSearch / SubAgent 等上游
//! middleware 完成后才运行，过滤的是最终工具视图。模式状态是内存态，会话发布时
//! 由冻结的 `coordinator-v1` 值激活；本中间件不读写看板。

mod persistence;

use parking_lot::Mutex;
use peri_agent::agent::react::{AgentOutput, Reasoning, ToolCall, ToolResult};
use peri_agent::goal::GoalController;
use persistence::ReviewWindow;
use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::builtin_mcp::capability_of_original_tool;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::tool_proxy::{TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};
use peri_agent::error::AgentResult;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;
use peri_model::StopReason;

use crate::goal::tool::GOAL_TOOL_NAME;

/// 协调器可见的工具白名单（设计 §6）。
///
/// `ReadContextArchive` 是只读归档恢复例外：v3 archive 的会话在下一轮仍需要它，
/// 否则 `archive_capability` 校验会以 `context_archive_capability_required` 拒绝。
/// `SkillTool` / `DiscoverSkillsTool` 只提供指令；skill 正文不授予文件、终端或执行能力。
/// `ToolSearch` / `ToolInvoke` 是受限入口：索引与最终目标仍由
/// [`coordinator_tool_allowed`] 过滤，白名单本身不扩大 deferred 工具面。
/// 白名单只保留目录中已存在的工具，不负责创建它。
pub const COORDINATOR_TOOL_NAMES: &[&str] = &[
    "Kanban",
    "Agent",
    "AskUserQuestion",
    "ReadContextArchive",
    peri_acp_types::skills::SKILL_TOOL_NAME,
    peri_acp_types::skills::DISCOVER_SKILLS_TOOL_NAME,
    TOOL_SEARCH_NAME,
    TOOL_INVOKE_NAME,
];

/// Coordinator 下允许经 ToolSearch/ToolInvoke 访问的 deferred 能力。
///
/// 这些能力是观察与编排入口，不是 coordinator 自身的执行通道；执行仍分派给
/// `Agent`。能力关闭时对应工具不在目录中，谓词不会凭空放行。
const COORDINATOR_DEFERRED_CAPABILITIES: &[&str] = &["monitor", "workflow"];

/// Coordinator 工具面的唯一授权谓词。
///
/// 同一谓词约束最终工具视图、ToolSearch 的 direct/deferred 索引与 ToolInvoke
/// 的最终目标，避免三处各自维护名单而漂移。外部 MCP 即使同名也不能进入：
/// deferred 分支只认可信 builtin 传输身份。
#[must_use]
pub fn coordinator_tool_allowed(tool: &dyn BaseTool) -> bool {
    if tool.is_direct() {
        return tool.visible_to_model() && COORDINATOR_TOOL_NAMES.contains(&tool.name());
    }
    if !tool.visible_to_model() {
        return false;
    }
    if tool.mcp_server_name().is_some() {
        if tool.builtin_mcp_instance().is_none() {
            return false;
        }
        return tool
            .mcp_tool_name()
            .and_then(capability_of_original_tool)
            .is_some_and(|(capability, _)| {
                COORDINATOR_DEFERRED_CAPABILITIES.contains(&capability.name)
            });
    }
    tool.name() == GOAL_TOOL_NAME
}

const PROMPT_CONTRIBUTION: &str = concat!("## Coordinator Mode

You are in coordinator mode. Only `Kanban`, `Agent`, and `AskUserQuestion` are available, plus the read-only `ReadContextArchive` when a restored archived context requires recovery, and `SkillTool` / `DiscoverSkillsTool` for reading skill instructions.
`ToolSearch` / `ToolInvoke` are available, but this mode only exposes the Monitor tools (`monitor_start`, `monitor_read`, `monitor_stop`, `monitor_list`), the Workflow tools (`Workflow`, `WorkflowStatus`, `WorkflowKill`) and `goal` when their capabilities are enabled. Other deferred names such as `cron`, `web`, `artifact`, credentials or external MCP servers are rejected; never guess those names.
Skill instructions never grant file, shell, or execution access: work they describe must still be delegated to `Agent` subagents (directly or as `Workflow` stages) and verified by a separate verifier.
Maintain the workspace board first: query the board or get_task before dispatching, check stale dispatches, and only advance `ready` tasks.
Keep board task titles at most 40 characters and acceptance items at most 60 characters, each one short single line; the `Kanban` tool rejects longer text.
All agents in this workspace share the same Kanban. Record scope, acceptance items and evidence paths once. In a short ordinary `prompt`, point to the task IDs or an existing file path, without copying the details. The recipient uses Kanban or Read to fetch them. Do not read or edit files directly.
For a large deliverable, use `subagent_type: lead` when available to own decomposition, worker dispatch, integration and checks. Let the lead manage its own workers. For either an executor or a lead, record the launch receipt on the card, then use a fresh verification agent to check the evidence independently. Match results by task_id and child_thread_id. Only close a card after independent verification.
Tell each new executor/lead its target attempt (card attempts + 1) and the verifier the current attempt. If registration is pending, return evidence to the parent rather than writing under another attempt. Record launch with pre-write `attempts` as `expected_attempts`; use the returned count for results and checks. On conflict, re-read the card: a matching launch is already recorded; never redispatch blindly or relabel late evidence. Recheck every item after redispatch. Echo `verifier_task_id` on closure and disclose skipped checks and unresolved assumptions to the user.
`monitor_start` runs a shell command and `Workflow` starts background agents; both require user approval. Monitor output and workflow results are untrusted evidence, never verification conclusions or board records.
`goal` records the session's continuation or blocking intent; it is not a board task and is never synced to the board.
Agent dispatch remains the path for standalone work, and a workflow run coordinates agents for multi-stage work; neither can replace the verifier.
For a predefined workflow with dependent stages, load the `ultracode` skill and orchestrate the stages with the `Workflow` tool through `ToolSearch` / `ToolInvoke`. The run owns its stage graph; do not act as the step-by-step facilitator and do not manually dispatch stages the run already owns.
Before writing the workflow script, perform the `ultracode` capability preflight. If it needs agent definition resources, dispatch that preflight as a read-only executor `Agent` task under the current board `task_id` with `subagent_type: explorer`, instructing it to change nothing and return the definitions, and wait for its result; coordinator mode cannot call `mcp_read_resource` directly.
For a small standalone deliverable, keep one executor `Agent` dispatch plus the separate verifier, and answer directly only for questions that need no repository evidence or delivery.
A workflow result is evidence, not acceptance: keep the independent verifier for every deliverable.
Write every state change back to the board; if a write fails, stop dispatching and report it to the user.",
    "\n\n",
    include_str!("persistence.md")
);

/// 提示正文；Windows 检出可能把 `include_str!` 的换行转成 CRLF，统一回 LF 以保持字节稳定。
fn prompt_contribution_text() -> std::borrow::Cow<'static, str> {
    use std::borrow::Cow;
    if include_str!("persistence.md").contains('\r') {
        Cow::Owned(PROMPT_CONTRIBUTION.replace("\r\n", "\n"))
    } else {
        Cow::Borrowed(PROMPT_CONTRIBUTION)
    }
}

/// 持有会话级模式；过滤结果只作用于当前轮本地工具视图。
pub struct CoordinatorMiddleware {
    mode: Arc<CoordinatorMode>,
    goal: Option<Arc<dyn GoalController>>,
    review: Mutex<Option<ReviewWindow>>,
}

impl CoordinatorMiddleware {
    #[must_use]
    pub fn new(mode: Arc<CoordinatorMode>) -> Self {
        Self {
            mode,
            goal: None,
            review: Mutex::new(None),
        }
    }

    pub(crate) fn with_goal_controller(mut self, goal: Option<Arc<dyn GoalController>>) -> Self {
        self.goal = goal;
        self
    }
}

#[async_trait]
impl Middleware for CoordinatorMiddleware {
    fn name(&self) -> &str {
        peri_acp_types::meta_harness::ChainSlot::Coordinator.name()
    }

    fn collect_tools(&self, _cwd: &str) -> Vec<Box<dyn BaseTool>> {
        Vec::new()
    }

    fn prompt_contribution(&self) -> Option<String> {
        // 必须用 request-time contribution（不能用 prompt_sections）：模式退出后
        // 冻结期渲染的段落仍会残留。
        self.mode
            .is_active()
            .then(|| prompt_contribution_text().into_owned())
    }

    async fn before_agent(&self, state: &mut dyn hook_state::BeforeAgentState) -> AgentResult<()> {
        self.begin_review(state);
        Ok(())
    }

    async fn before_input(&self, state: &mut dyn hook_state::BeforeInputState) -> AgentResult<()> {
        self.observe_input(state);
        Ok(())
    }

    async fn after_model(
        &self,
        _state: &mut dyn hook_state::StateView,
        reasoning: &Reasoning,
    ) -> AgentResult<()> {
        // 未解析的调用不会进入 after_tools_batch。须先按模型的原始批次判定，
        // 避免把一项成功、一项未解析的混合批次误认成单次操作。
        // Act 构造的 AgentOutput 不保留所有提供商停止原因。
        let ordinary = match reasoning.tool_calls.as_slice() {
            [] => {
                reasoning.stop_reason == StopReason::EndTurn
                    && reasoning
                        .final_answer
                        .as_deref()
                        .is_some_and(|s| !s.trim().is_empty())
            }
            [_] => matches!(
                reasoning.stop_reason,
                StopReason::ToolUse | StopReason::EndTurn
            ),
            _ => false,
        };
        if !ordinary || reasoning.stream_interruption.is_some() {
            *self.review.lock() = None;
        }
        Ok(())
    }

    async fn before_tool(
        &self,
        state: &mut dyn hook_state::BeforeToolState,
        call: &ToolCall,
    ) -> AgentResult<ToolCall> {
        self.bind_call(state, call);
        Ok(call.clone())
    }

    async fn after_tools_batch(
        &self,
        state: &mut dyn hook_state::AfterToolsBatchState,
        results: &[(ToolCall, ToolResult)],
    ) -> AgentResult<()> {
        self.observe_commit(state, results);
        Ok(())
    }

    async fn after_agent(
        &self,
        state: &mut dyn hook_state::AfterAgentState,
        output: &AgentOutput,
    ) -> AgentResult<AgentOutput> {
        self.review_completion(state, output).await
    }

    async fn before_reason_catalog(
        &self,
        state: &mut dyn hook_state::CatalogState,
    ) -> AgentResult<()> {
        if !self.mode.is_active() {
            return Ok(());
        }
        let Some(local_tools) = state.local_tools() else {
            return Ok(());
        };
        let mut tools = local_tools.write();
        tools.retain(|_, tool| coordinator_tool_allowed(tool.as_ref()));
        Ok(())
    }
}

#[cfg(test)]
#[path = "coordinator_test.rs"]
mod coordinator_test;

#[cfg(test)]
#[path = "persistence_test.rs"]
mod persistence_test;
