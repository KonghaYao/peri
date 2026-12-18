//! `CoordinatorMiddleware`：会话级模式开关、工具面收缩与分派规则提示。
//!
//! 该槽位必须最后装配：`before_reason_catalog` 在 ToolSearch / SubAgent 等上游
//! middleware 完成后才运行，过滤的是最终工具视图。模式状态是内存态，会话发布时
//! 由冻结的 `coordinator-v1` 值激活；本中间件不读写看板。

use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::builtin_mcp::{capability, is_v5_server_name, original_tool_name_of_effective};
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::tool_proxy::{PROXY_NAME_FIELD, TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};
use peri_agent::agent::react::{ToolCall, ToolResult};
use peri_agent::error::AgentResult;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;

use crate::goal::tool::GOAL_TOOL_NAME;

/// 协调器可见的原生 direct 工具。
///
/// `ReadContextArchive` 是只读归档恢复例外：v3 archive 的会话在下一轮仍需要它，
/// 否则 `archive_capability` 校验会以 `context_archive_capability_required` 拒绝。
/// `SkillTool` / `DiscoverSkillsTool` 只提供指令；skill 正文不授予文件、终端或执行能力。
/// `ToolSearch` / `ToolInvoke` 是受限入口：索引与最终目标仍由
/// [`coordinator_tool_allowed`] 过滤，白名单本身不扩大 deferred 工具面。
/// 白名单只保留目录中已存在的工具，不负责创建它。
pub const COORDINATOR_TOOL_NAMES: &[&str] = &[
    "AskUserQuestion",
    "ReadContextArchive",
    peri_acp_types::skills::SKILL_TOOL_NAME,
    peri_acp_types::skills::DISCOVER_SKILLS_TOOL_NAME,
    TOOL_SEARCH_NAME,
    TOOL_INVOKE_NAME,
];

/// 权限审批和 Agent 的只读能力推断共用同一套 Board 写操作判据。
/// 调用者先把 builtin 工具归一为原名，新增模型操作默认按写处理。
pub(crate) fn is_board_mutation(original_name: &str) -> bool {
    capability("board").is_some_and(|board| {
        board.tools.iter().any(|decl| {
            decl.model_visible
                && decl.original_name != "BoardStatus"
                && decl.original_name.eq_ignore_ascii_case(original_name)
        })
    })
}

/// 用同一谓词裁剪最终目录、ToolSearch 索引和 ToolInvoke 的真实目标。
/// Board 既要由 builtin 传输提供，也要匹配声明中的可见模型名和原始身份。
/// 这样，伪造名称的外部 MCP、宿主回填接口和直接执行入口都无法借道。
#[must_use]
pub fn coordinator_tool_allowed(tool: &dyn BaseTool) -> bool {
    if !tool.visible_to_model() {
        return false;
    }
    if tool.is_direct() {
        return tool.mcp_server_name().is_none() && COORDINATOR_TOOL_NAMES.contains(&tool.name());
    }
    let Some(server) = tool.mcp_server_name() else {
        return tool.name() == GOAL_TOOL_NAME;
    };
    if !is_v5_server_name(server) || tool.builtin_mcp_instance() != Some(server) {
        return false;
    }
    capability("board").is_some_and(|board| {
        board.tools.iter().any(|decl| {
            decl.model_visible
                && decl.model_name == tool.name()
                && tool.mcp_tool_name() == Some(decl.original_name)
        })
    })
}

const PROMPT_CONTRIBUTION: &str = "## Coordinator Mode
Own the user's goal, decisions, acceptance criteria and final answer. For a question that needs no investigation or action, answer directly. Clarify material ambiguity with `AskUserQuestion`. Use `ReadContextArchive` for archived context when available. `SkillTool` and `DiscoverSkillsTool` supply instructions and never grant file, shell, or execution access. When asked to build or tune the team, discover and load `build-teams` if available.
Delegate repository work through the built-in Board. Use `ToolSearch` (e.g. `select:mcp__peri__BoardStatus,mcp__peri__BoardPlan`) then `ToolInvoke` with the exact returned name and arguments. Do not start separate agents, workflows or monitors. Use `goal` only for the session's continuation intent. It is never synced to the board.
Read BoardStatus before dispatch, after interruption and on each Goal reminder. Reuse compatible active work and wait for the host to deliver its results. Submit BoardPlan only for uncovered work, with a stable requestId and tasks. Describe scope, approved inputs, output, constraints, evidence and acceptance in each task. Reference earlier tasks in that batch by key objects in needs, existing tasks by their returned IDs. Preserve the original request on retry. Reconcile uncertain results before submitting more work. Task results and reasons are stored in full without truncation. For a long result owned by this session, use BoardStatus with view=result, taskId and epoch. Read the returned result pages in order and concatenate them until the cursor is empty; pagination only splits the stored text for reading.
Give each independent output one owner. Submit independent tasks together in one BoardPlan within budget and prioritize the critical path; the host claims and runs them concurrently. Use labels.resource for explicit mutually exclusive targets; task kind never serializes work. Recheck release, versions and assumptions before reuse. Assign ongoing work to an employee via BoardMembers and for. Contractors handle one bounded task. Use BoardMessage for discussion, BoardReport for evidence, BoardControl for changes and blockers. A role name alone cannot establish read-only access.
For optimization, specify workload, baseline, target, correctness checks and the upper bound on joint gains, counting overlaps once. Request evidence for unknown baselines or bounds. Test disputed assumptions with the smallest discriminating test, a falsifiable prediction and fixed inputs. Exploratory evidence cannot replace verification.
Create a separate independent review task (labels.kind=review) depending on each implementation. Gate integration on successful reviews. Require evidence for the actual artifact version and record skipped checks. If review rejects a candidate, keep review blocked, add a repair task depending on the implementation, update the complete review dependency list, then unblock for recheck. Do not release downstream work early.
A plan receipt acknowledges publication only. The host claims tasks, renews leases and delivers results. Yield without polling only for a live task or confirmed wake event. Otherwise report the blocker and resumption condition. Promise timed checks only with a reliable clock and wakeup. On completion, reconcile the latest user intent, evidence and independent checks before reporting results, remaining risks and unverified items.";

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
        Ok(())
    }

    async fn after_tool(
        &self,
        _state: &mut dyn hook_state::AfterToolState,
        call: &ToolCall,
        result: &ToolResult,
    ) -> AgentResult<()> {
        // A fast model can yield before the MCP invalidation reaches the
        // consumer. A successful publication keeps this print turn alive
        // until the consumer has reconciled a new snapshot.
        if !result.is_error && self.mode.board_wait_updates().is_some() {
            let effective = if call.name == TOOL_INVOKE_NAME {
                call.input[PROXY_NAME_FIELD].as_str().unwrap_or_default()
            } else {
                call.name.as_str()
            };
            let tool = original_tool_name_of_effective(effective).unwrap_or(effective);
            if matches!(tool, "BoardPlan" | "BoardControl" | "BoardMessage") {
                self.mode
                    .set_board_count(self.mode.board_wait_count().saturating_add(1));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "coordinator_test.rs"]
mod coordinator_test;
