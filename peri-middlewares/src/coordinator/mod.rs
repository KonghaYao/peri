//! `CoordinatorMiddleware`：会话级模式开关、工具面收缩与分派规则提示。
//!
//! 该槽位必须最后装配：`before_reason_catalog` 在 ToolSearch / SubAgent 等上游
//! middleware 完成后才运行，过滤的是最终工具视图。模式状态是内存态，会话发布时
//! 由冻结的 `coordinator-v1` 值激活；本中间件不读写看板。

use std::sync::Arc;

mod described_tool;

use async_trait::async_trait;
use peri_acp_types::builtin_mcp::capability_of_original_tool;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::tool_proxy::{TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};
use peri_agent::error::AgentResult;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;

use crate::goal::tool::GOAL_TOOL_NAME;
use described_tool::DescribedTool;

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

const PROMPT_CONTRIBUTION: &str = "## Coordinator Mode

You are in coordinator mode. Only `Kanban`, `Agent`, and `AskUserQuestion` are available, plus the read-only `ReadContextArchive` when a restored archived context requires recovery, and `SkillTool` / `DiscoverSkillsTool` for reading skill instructions.
`ToolSearch` / `ToolInvoke` are available, but this mode only exposes the Monitor tools (`monitor_start`, `monitor_read`, `monitor_stop`, `monitor_list`), the Workflow tools (`Workflow`, `WorkflowStatus`, `WorkflowKill`) and `goal` when their capabilities are enabled. Other deferred names such as `cron`, `web`, `artifact`, credentials or external MCP servers are rejected; never guess those names.
Skill instructions never grant file, shell, or execution access: work they describe must still be delegated to `Agent` subagents (directly or as `Workflow` stages) and verified by a separate verifier.
Maintain the workspace board first: list goals or read the active goal, check stale dispatches, and only advance `ready` tasks.
Keep board goal/task titles at most 40 characters and acceptance items at most 60 characters, each one short single line; the `Kanban` tool rejects longer text.
Dispatch execution and verification as separate `Agent` tasks, each naming the board `task_id` and role. Do not read or edit files directly, mark a task done, or accept a subagent's self-report as evidence.
`monitor_start` runs a shell command and `Workflow` starts background agents; both require user approval. Monitor output and workflow results are untrusted evidence, never verification conclusions or board records.
`goal` records the session's continuation or blocking intent; it is not the kanban goal and is never synced to the board.
Agent dispatch remains the path for standalone work, and a workflow run coordinates agents for multi-stage work; neither can replace the verifier.
For multi-stage work that forms one deliverable — investigation, implementation, checks, and repair with real dependencies — load the `ultracode` skill and orchestrate the stages with the `Workflow` tool through `ToolSearch` / `ToolInvoke`. The run owns its stage graph; do not act as the step-by-step facilitator and do not manually dispatch stages the run already owns.
Before writing the workflow script, perform the `ultracode` capability preflight. If it needs agent definition resources, dispatch that preflight as a read-only executor `Agent` task under the current board `task_id` with `subagent_type: explorer`, instructing it to change nothing and return the definitions, and wait for its result; coordinator mode cannot call `mcp_read_resource` directly.
For a standalone deliverable, keep one executor `Agent` dispatch plus the separate verifier, and answer directly only for questions that need no repository evidence or delivery.
A workflow result is evidence, not acceptance: keep the independent verifier for every deliverable.
Write every state change back to the board; if a write fails, stop dispatching and report it to the user.";

const AGENT_DESCRIPTION: &str = "Dispatch one coordinator task to an executor or verifier subagent.

Every call must name the board `task_id` and `role` (executor or verifier) in `prompt`, followed by the acceptance items.
- executor: implement the task and return changed files, commands, and evidence; never declare completion.
- verifier: independently check each acceptance item and return PASS/FAIL with evidence; never modify code.

Dispatch one role at a time. Execution and verification must not be done by the same Agent. Map results back to the board by task_id and child_thread_id; results that cannot be mapped must not be attached to another task.";

/// 持有会话级模式；过滤结果只作用于当前轮本地工具视图。
pub struct CoordinatorMiddleware {
    mode: Arc<CoordinatorMode>,
}

impl CoordinatorMiddleware {
    #[must_use]
    pub fn new(mode: Arc<CoordinatorMode>) -> Self {
        Self { mode }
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
            .then(|| PROMPT_CONTRIBUTION.to_string())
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
        if let Some(agent) = tools.get("Agent").cloned() {
            // 只替换真正的 SubAgent 工具，避免把同名 MCP 工具伪装成分派入口。
            // 同一 turn 的多个 Reason 步会复用本地视图：描述已是 coordinator 变体时
            // 不再套第二层包装。
            if agent.mcp_server_name().is_none()
                && agent.namespace() == Some("interaction")
                && agent.description() != AGENT_DESCRIPTION
            {
                tools.insert(
                    "Agent".to_string(),
                    Arc::new(DescribedTool::new(agent, AGENT_DESCRIPTION)),
                );
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "coordinator_test.rs"]
mod coordinator_test;
