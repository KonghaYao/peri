//! `CoordinatorMiddleware`：会话级模式开关、工具面收缩与分派规则提示。
//!
//! 该槽位必须最后装配：`before_reason_catalog` 在 ToolSearch / SubAgent 等上游
//! middleware 完成后才运行，过滤的是最终工具视图。模式状态是内存态，会话发布时
//! 由冻结的 `coordinator-v1` 值激活；本中间件不读写看板。

use std::sync::Arc;

mod described_tool;

use async_trait::async_trait;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_agent::error::AgentResult;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;

use described_tool::DescribedTool;

/// 协调器可见的工具白名单（设计 §6）。
///
/// `ReadContextArchive` 是只读归档恢复例外：v3 archive 的会话在下一轮仍需要它，
/// 否则 `archive_capability` 校验会以 `context_archive_capability_required` 拒绝。
/// `SkillTool` / `DiscoverSkillsTool` 只提供指令；skill 正文不授予文件、终端或执行能力。
/// 白名单只保留目录中已存在的工具，不负责创建它。
pub const COORDINATOR_TOOL_NAMES: &[&str] = &[
    "Kanban",
    "Agent",
    "AskUserQuestion",
    "ReadContextArchive",
    peri_acp_types::skills::SKILL_TOOL_NAME,
    peri_acp_types::skills::DISCOVER_SKILLS_TOOL_NAME,
];

const PROMPT_CONTRIBUTION: &str = "## Coordinator Mode

You are in coordinator mode. Only `Kanban`, `Agent`, and `AskUserQuestion` are available, plus the read-only `ReadContextArchive` when a restored archived context requires recovery, and `SkillTool` / `DiscoverSkillsTool` for reading skill instructions.
Skill instructions never grant file, shell, or execution access: any work they describe must still be dispatched as an `Agent` task and verified by a separate verifier.
Maintain the workspace board first: list goals or read the active goal, check stale dispatches, and only advance `ready` tasks.
Keep board goal/task titles at most 40 characters and acceptance items at most 60 characters, each one short single line; the `Kanban` tool rejects longer text.
Dispatch execution and verification as separate `Agent` tasks, each naming the board `task_id` and role. Never read or edit files, run commands, mark a task done, or accept a subagent's self-report as evidence.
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
        tools.retain(|name, _| COORDINATOR_TOOL_NAMES.contains(&name.as_str()));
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
