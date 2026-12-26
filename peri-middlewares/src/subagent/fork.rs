//! Fork semantics: tool filtering, pre-launch context gate, fork directive
//! construction, agent override extraction.
//!
//! Pure computation functions for sub-agent inheritance from parent agent.
//! No async, no external state mutation — safe for unit testing without mocks.

use std::sync::Arc;

use peri_agent::tools::{BaseTool, ContextUsage};

use crate::tool_search::core_tools::{TOOL_AGENT, TOOL_ASK_USER};
use crate::tools::ArcToolWrapper;
use peri_acp_types::agents::AgentOverrides;
use peri_mcp_core::agent_definition::ToolsValue;

/// Fork 启动时父会话上下文使用率上限（百分比）。
///
/// fork 继承父会话完整上下文，接近上下文上限时启动等于把压力整体转嫁给子执行；
/// 高于本上限时拒绝 fork 并引导调用方改用非 fork 子 agent。
pub const FORK_CONTEXT_USAGE_LIMIT_PERCENT: f64 = 75.0;

/// Fork 上下文门（启动前评估，纯函数）。
///
/// - `None`（无 context budget 或无估算）→ 无法评估，放行；
/// - `≤ 75%` → 放行；
/// - `> 75%` → 拒绝，返回引导改用非 fork 子 agent 的错误文本。
pub fn fork_context_usage_gate(usage: Option<ContextUsage>) -> Result<(), String> {
    let Some(percent) = usage.and_then(|u| u.percent()) else {
        return Ok(());
    };
    if percent <= FORK_CONTEXT_USAGE_LIMIT_PERCENT {
        return Ok(());
    }
    Err(format!(
        "Error: fork mode is unavailable: the parent context is at {percent:.1}% usage, \
         above the {limit:.0}% fork limit. A fork inherits the full parent context, so it \
         cannot start at this context pressure. Use a non-fork sub-agent instead: call Agent \
         with a subagent_type and a self-contained prompt (subagents always run in the \
         background), or resume an existing child thread with resume_thread_id.",
        limit = FORK_CONTEXT_USAGE_LIMIT_PERCENT
    ))
}

/// 子链不持有的 builtin 实例（按 `BaseTool::builtin_mcp_instance()` 的**可信
/// 实例身份**判定，不按工具名猜）：
/// - `cron`：v4 起是 builtin 实例，子链没有其持有者，因此不进入子执行；
/// - `workflow`：编排能力（`mcp__workflow__Workflow` / `WorkflowStatus` /
///   `WorkflowKill`）整体不进入子执行（workflow as MCP P5：按实例整体排除，
///   不再按裸名 `Workflow` 逐名猜）。
pub const CHILD_ABSENT_BUILTIN_INSTANCES: [&str; 2] = ["cron", "workflow"];

/// 子 Agent 继承策略（**单一权威**，与 `subagent/tool/descriptions/agent.md`
/// 的继承声明同一契约）：父工具集中这些扩展面不进入子执行——
/// 父级 `Agent`（lead 另行绑定一跳工具）、`RestartWorkspace`、`AskUserQuestion`（子链无提问持有者，与子能力投影
/// `subagent_chain_capabilities` 的 ask_user=false 一致）、builtin `cron` 与
/// `workflow` 实例的全部工具（P5：workflow 的排除按实例身份整体处理）。
///
/// 定义型（[`canonical_tool_filter`] 组合本函数）与前台/后台 fork 共用本函数；
/// deferred 搜索与执行消费同一 `tool_filter`（`SessionToolCatalog::with_filter`
/// 的 published 视图派生 ToolSearch 索引），因此 direct 与 deferred 同步闭合。
///
/// Plugin 扩展面无需在此列：插件命令不是模型工具，插件声明的 MCP server 不进入
/// `build_parent_tools`（其只桥接 builtin 实例），不会经继承进入子执行——不新增
/// 按名字猜插件的第二份名单。名字匹配对用户 MCP 同名工具是 fail-closed 的过度
/// 过滤，不是放行。
#[must_use]
pub fn child_inheritance_filter() -> peri_agent::session::tool_catalog::ToolFilter {
    std::sync::Arc::new(|tool: &dyn BaseTool| {
        let excluded = tool.name() == TOOL_AGENT
            || tool.name() == TOOL_ASK_USER
            || tool
                .name()
                .eq_ignore_ascii_case(peri_acp_types::meta_harness::RESTART_WORKSPACE_TOOL)
            || tool.builtin_mcp_instance().is_some_and(|instance| {
                if peri_acp_types::builtin_mcp::is_v5_server_name(instance) {
                    // 单出口按工具所属能力排除（不按出口名整体排除）。
                    tool.mcp_tool_name()
                        .and_then(peri_acp_types::builtin_mcp::capability_of_original_tool)
                        .is_some_and(|(capability, _)| {
                            CHILD_ABSENT_BUILTIN_INSTANCES.contains(&capability.legacy_instance)
                        })
                } else {
                    CHILD_ABSENT_BUILTIN_INSTANCES.contains(&instance)
                }
            });
        !excluded
    })
}

#[must_use]
pub fn canonical_tool_filter(
    allowed: &ToolsValue,
    disallowed: &ToolsValue,
) -> peri_agent::session::tool_catalog::ToolFilter {
    definition_filter(allowed, disallowed, false)
}

/// 只允许会话重新绑定的本地 Agent。名字相同的外部工具在目录刷新时也不能进入。
pub(super) fn definition_filter(
    allowed: &ToolsValue,
    disallowed: &ToolsValue,
    worker_dispatch: bool,
) -> peri_agent::session::tool_catalog::ToolFilter {
    let allowed = match allowed {
        ToolsValue::Empty => None,
        ToolsValue::NoTools => Some(Vec::new()),
        // A lone `*` inherits all. In a mixed list it was never a wildcard:
        // preserve the explicit names without widening the child tool set.
        ToolsValue::List(names) if names.len() == 1 && names[0] == "*" => Some(names.clone()),
        ToolsValue::List(names) => {
            Some(names.iter().filter(|name| *name != "*").cloned().collect())
        }
    };
    let policy = peri_agent::session::tool_catalog::ToolFilterPolicy::canonical(
        allowed,
        disallowed.to_vec(),
    );
    // 定义型与 fork 共用同一继承策略（含 Agent/AskUser/cron/workflow 实例），
    // 再叠加定义自身的 allow/disallow 策略。
    let inheritance = child_inheritance_filter();
    Arc::new(move |tool| {
        let dispatcher = worker_dispatch
            && tool.name() == TOOL_AGENT
            && tool.mcp_server_name().is_none()
            && tool.namespace() == Some("interaction")
            && tool.is_direct();
        (dispatcher || inheritance(tool)) && policy(tool)
    })
}

/// Filter tools from parent set based on agent definition's tools/disallowedTools fields.
///
/// Rules:
/// - `tools` is omitted -> inherit all parent tools (but always exclude `Agent` itself to prevent recursion)
/// - `tools: []` -> inherit no parent tools
/// - `tools` has value -> only keep tools in the list (also exclude `Agent`)
/// - `tools: ["*"]` alone inherits all; `*` in a mixed list adds no permissions
/// - then remove tools listed in `disallowed_tools` from the result
///
/// Matching is case-insensitive. Explicit builtin allowlists also check the bound
/// tool source, so an external MCP tool named `Read` cannot enter a read-only agent.
#[must_use]
pub fn filter_tools(
    parent_tools: &[Arc<dyn BaseTool>],
    allowed: &ToolsValue,
    disallowed: &ToolsValue,
) -> Vec<Box<dyn BaseTool>> {
    let filter = canonical_tool_filter(allowed, disallowed);

    parent_tools
        .iter()
        .filter(|tool| filter(tool.as_ref()))
        .map(|tool| Box::new(ArcToolWrapper(Arc::clone(tool))) as Box<dyn BaseTool>)
        .collect()
}

/// Extract [`AgentOverrides`] from already-parsed agent definition fields.
///
/// Returns `None` when all fields are empty (no overrides needed).
///
/// `mode: "full"` 在下游 `PromptTemplate::with_overrides` 中只替换
/// PersonaDomain 层；不可替换层（安全/工程/能力/运行时边界）始终渲染。
pub fn overrides_from_agent_def(
    system_prompt: &str,
    tone: Option<&str>,
    proactiveness: Option<&str>,
    mode: Option<&str>,
) -> Option<AgentOverrides> {
    let persona = if system_prompt.is_empty() {
        None
    } else {
        Some(system_prompt.to_string())
    };
    let overrides = AgentOverrides {
        persona,
        tone: tone.map(str::to_owned),
        proactiveness: proactiveness.map(str::to_owned),
        mode: mode.map(str::to_owned),
    };
    if overrides.is_empty() {
        None
    } else {
        Some(overrides)
    }
}

// ─── fork / bg-fork / prediction 指令模板（L3 迁至 peri-agent，此处 re-export
// 保持调用方兼容；mod.rs 统一对外 re-export） ───
pub use peri_agent::session::subagent::{
    build_bg_fork_directive, build_fork_directive, build_prediction_directive,
};

#[cfg(test)]
#[path = "fork_test.rs"]
mod tests;
