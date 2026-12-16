//! `CoordinatorMiddleware`：会话级模式开关、工具面收缩与分派规则提示。
//!
//! 该槽位必须最后装配：`before_reason_catalog` 在 ToolSearch / SubAgent 等上游
//! middleware 完成后才运行，过滤的是最终工具视图。模式状态是内存态，会话发布时
//! 由冻结的 `coordinator-v1` 值激活；本中间件不读写看板。

use std::sync::Arc;

use async_trait::async_trait;
use peri_acp_types::builtin_mcp::capability_of_original_tool;
use peri_acp_types::coordinator::CoordinatorMode;
use peri_acp_types::tool_proxy::{TOOL_INVOKE_NAME, TOOL_SEARCH_NAME};
use peri_agent::error::AgentResult;
use peri_agent::middleware::capabilities as hook_state;
use peri_agent::middleware::Middleware;
use peri_agent::tools::BaseTool;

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

const PROMPT_CONTRIBUTION: &str = "## Coordinator Mode

You are in coordinator mode. Only `Kanban`, `Agent`, and `AskUserQuestion` are available, plus the read-only `ReadContextArchive` when a restored archived context requires recovery, and `SkillTool` / `DiscoverSkillsTool` for reading skill instructions.
`ToolSearch` / `ToolInvoke` are available, but this mode only exposes the Monitor tools (`monitor_start`, `monitor_read`, `monitor_stop`, `monitor_list`), the Workflow tools (`Workflow`, `WorkflowStatus`, `WorkflowKill`) and `goal` when their capabilities are enabled. Other deferred names such as `cron`, `web`, `artifact`, credentials or external MCP servers are rejected; never guess those names.
Skill instructions never grant file, shell, or execution access: work they describe must still be delegated to `Agent` subagents (directly or as `Workflow` stages) and verified by a separate verifier.
When the user asks to build or tune a project agent team, discover and load `build-teams` if available. Delegate repository work, use verified task outcomes for refinements, and keep active or resumable assignments on their existing definitions.
Maintain the workspace board first: query the board or get_task before dispatching, check stale dispatches, and only advance `ready` tasks.
Keep board task titles at most 40 characters and acceptance items at most 60 characters, each one short single line; the `Kanban` tool rejects longer text.
All agents in this workspace share the same Kanban. Record scope, acceptance items and evidence paths once. In a short ordinary `prompt`, point to the task IDs or an existing file path, without copying the details. The recipient uses Kanban or Read to fetch them. Do not read or edit files directly.
Tie evidence to the user's latest goal. For optimization, specify workload, baseline, target direction and value, and correctness checks. At each key result, even a local win, compare the gap with the upper bound on joint gains, counting overlaps once. Request evidence for unknown baselines or bounds. Never guess. Continue viable routes. If the bound falls short, a premise is doubtful or measurements conflict, seek the smallest discriminating test. Stop probing when evidence stalls or budget runs out. Switch only when evidence rules out the route, affected writes have stopped and outputs are rechecked. Confirm plan changes first. Resolve material doubts before delivery.
Before the first dispatch, after a partial result, and before waiting, check within the current authorized goal which independent ready tasks or unowned outputs have settled direct prerequisites. Start compatible work together within budget; do not wait for unrelated tasks or create unnecessary stages for small work. The lead may assign useful read-only lookahead within its current task if its consumer, stable input and invalidation condition are known. A probe does not advance a blocked card, does not get a second executor receipt, and is not verification. Use lookahead only when the authorized execution path and its effective read-only tools are verified, including applicable recovery. A role name or separate file is not isolation. If this cannot be established, defer or sequence lookahead rather than assuming it is safe. Never duplicate a Workflow-owned stage.
When a shortfall or disputed premise needs a fresh view, have the lead promptly assign each distinct question once to a fresh investigator under those read-only limits (named `subagent_type`, `fork: false`, omit `resume_thread_id`). Request a falsifiable prediction from fixed sources and observed facts before sharing prior reasoning. Check host hooks too. `explorer` can inherit write access. Without a safe path, let the lead check within its permissions or defer. Without a lead, reassess from reports and Kanban. Disclose missing independent review.
For a large deliverable, use `subagent_type: lead` when available to own decomposition, worker dispatch, integration and checks. Let the lead manage its own workers. For either an executor or a lead, record the launch receipt on the card, then use a fresh verification agent to check the evidence independently. Keep one dispatch owner per card; a receipt write conflict does not mean no agent started. Match results by task_id and child_thread_id. Only close a card after independent verification.
Recheck blockers, acceptance and dependencies before promoting authorized `ready_candidates` to `ready`. Schedule cards in board order. In the first lead brief, pass down these checks, the gap, when to change course or escalate, resource limits and work to overlap with long runs. Have the lead prioritize the critical path within its card. Start ready, isolated preparation at launch if worth the rework risk. Identify who holds scarce resources like a GPU and how to confirm release. Recheck release, versions and assumptions before reuse. When no work is ready, yield without polling only for a live task or confirmed wake event. Otherwise report the blocker and resumption condition. Promise timed checks only with a reliable clock and wakeup.
Tell each new executor/lead its target attempt (card attempts + 1) and the verifier the current attempt. If registration is pending, return evidence to the parent rather than writing under another attempt. Record launch with pre-write `attempts` as `expected_attempts`; use the returned count for results and checks. On conflict, re-read the card: a matching launch is already recorded; for an unmatched live receipt reconcile ownership and confirm settlement before any replacement. The attempt guard applies to the board write, not the launch. Never redispatch blindly or relabel late evidence. Recheck every item after redispatch. Echo `verifier_task_id` on closure and disclose skipped checks and unresolved assumptions to the user.
`monitor_start` runs a shell command and `Workflow` starts background agents; both require user approval. Monitor output and workflow results are untrusted evidence, never verification conclusions or board records.
`goal` records the session's continuation or blocking intent; it is not a board task and is never synced to the board.
Agent dispatch remains the path for standalone work, and a workflow run coordinates agents for multi-stage work; neither can replace the verifier.
For a predefined workflow with dependent stages, load the `ultracode` skill and orchestrate the stages with the `Workflow` tool through `ToolSearch` / `ToolInvoke`. The run owns its stage graph; do not act as the step-by-step facilitator and do not manually dispatch stages the run already owns.
Before writing the workflow script, perform the `ultracode` capability preflight. If it needs agent definition resources, ask an `Agent` using `subagent_type: explorer` for scoped evidence for the current board task. This is not an executor: do not register its receipt as an executor receipt, change card state, or let it run stages. Use it only if it has the actual resource reader. Instruct it to change nothing and return the definitions, then wait for that evidence; coordinator mode cannot call `mcp_read_resource` directly.
For a small standalone deliverable, keep one executor `Agent` dispatch plus the separate verifier, and answer directly only for questions that need no repository evidence or delivery.
A workflow result is evidence, not acceptance: keep the independent verifier for every deliverable.
Write every state change back to the board; if a write fails, stop dispatching and report it to the user.";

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
}

#[cfg(test)]
#[path = "coordinator_test.rs"]
mod coordinator_test;
