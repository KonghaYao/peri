//! Session-local 工具视图与当前 MCP 目录绑定；不写宿主共享表。
use crate::agent::stages::SharedToolMap;
use crate::session::exec::stage_builder::StageBuildError;
use crate::session::tool_catalog::SessionToolCatalog;
use crate::session::tool_catalog::ToolFilterPolicy;
use crate::tools::BaseTool;
use parking_lot::RwLock;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::sync::Arc;

/// 构造 session/turn 级工具视图（MetaHarness 设计 §2.5 关闭语义防御面）。
///
/// 基础 `shared_tools` 是宿主级共享 registry（2026-08-15 职责拆分后生产
/// 路径写入点归零，见 `MIDDLEWARE_TOOL_NAMES` 注释的事实核查更新；
/// middleware 工具从不写入——只经 `chain.collect_tools()` 进入本函数产出
/// 的每 turn 本地视图）。本函数从基础表复制时剔除"middleware 静态工具名
/// 且不在当前链工具集合"的条目，再 merge 当前链工具：disabled session
/// 的本地视图不得看到残留的 middleware 工具，enabled session 视图不受
/// 影响。动态 MCP bridge 工具（`mcp__{server}__{tool}`）不进入共享
/// registry，无需剔除。
///
/// 已迁移的 web、artifact、cron 和 workspace 能力由 MCP 链收集，
/// 不属于 `MIDDLEWARE_TOOL_NAMES`。system direct 工具使用原名，deferred
/// 工具保留 MCP 前缀；关闭能力由 builtin 关闭集过滤（IF-D10）。
/// 非 middleware 路径注册的同名工具不能因 builtin 关闭而被误删。
/// 合并当前链时按名称、大小写和别名保留先入者，并记录冲突 warning。
///
/// 反向断言见 `tools_test.rs::migrated_naked_names_are_no_longer_excluded`。
pub(super) fn build_session_tool_view(
    shared_tools: &RwLock<BTreeMap<String, Arc<dyn BaseTool>>>,
    middleware_tools: Vec<Box<dyn BaseTool>>,
) -> SharedToolMap {
    let live_names: HashSet<&str> = middleware_tools.iter().map(|t| t.name()).collect();
    let mut local: BTreeMap<String, Arc<dyn BaseTool>> = shared_tools
        .read()
        .iter()
        .filter(|(name, _)| {
            // 剔除按名匹配（工具对象不携带来源信息）：非 middleware 来源的
            // 同名工具（如 plugin/外部注册的 "Bash"）在对应 middleware 关闭
            // 时也会被剔出本地视图——保守方向（宁可误伤不可泄漏），
            // `live_names` 保护当前链注册的同名工具。
            //
            // 剔除面只认「当前仍在 `MIDDLEWARE_TOOL_NAMES` 内」的名字：已迁移裸名
            // （web / artifact / cron / workspace 共 13 枚）不在表内 ⇒ 非 middleware
            // 路径注册的同名工具不再被剔除（见函数文档的覆盖边界说明）。
            !peri_acp_types::meta_harness::MIDDLEWARE_TOOL_NAMES.contains(&name.as_str())
                || live_names.contains(name.as_str())
        })
        .map(|(k, v)| (k.clone(), Arc::clone(v)))
        .collect();
    for tool in middleware_tools {
        let arc: Arc<dyn BaseTool> = Arc::from(tool);
        // The view is rebuilt each turn. Existing bindings win within this view.
        if let Some(winner) = local.values().find(|existing| {
            crate::session::tool_catalog::tool_names_conflict(existing.as_ref(), arc.as_ref())
        }) {
            crate::session::tool_catalog::warn_tool_collision(winner.as_ref(), arc.as_ref());
            continue;
        }
        local.insert(arc.name().to_string(), arc);
    }
    Arc::new(RwLock::new(local))
}

pub(super) fn register_tool_catalog(
    session_tools: &SharedToolMap,
    disabled: HashSet<String>,
    session_mcp_catalog: Option<Arc<dyn peri_acp_types::ports::SessionMcpCatalogPort>>,
) -> Result<Arc<SessionToolCatalog>, StageBuildError> {
    use peri_acp_types::meta_harness::{AssemblyPlan, ChainSlot, ExecutionProfile};

    let plan = AssemblyPlan::new(&disabled, ExecutionProfile::Main);
    let tool_filter =
        ToolFilterPolicy::with_mcp_policy(disabled, Arc::new(|_| true), ExecutionProfile::Main);
    let catalog = Arc::new(SessionToolCatalog::try_with_filter(
        session_tools.read().clone(),
        plan.contains(ChainSlot::Mcp)
            .then_some(session_mcp_catalog)
            .flatten(),
        tool_filter,
    )?);
    // 首个 before_agent 与后续 Reason 使用同一策略过滤后的视图。
    *session_tools.write() = catalog.snapshot().tool_map();
    Ok(catalog)
}

#[cfg(test)]
#[path = "tools_test.rs"]
mod tests;
