//! StageContext 的可选运行依赖；按原 builder 顺序逐项注入。
use crate::agent::stages::StageContextBuilder;
use crate::agent::token::ContextBudget;
use peri_acp_types::compact::CompactConfig;
use peri_acp_types::goal::GoalController;
use std::sync::Arc;

pub(super) struct StageDependencies {
    pub(super) goal_controller: Option<Arc<dyn GoalController>>,
    pub(super) context_budget: Option<ContextBudget>,
    pub(super) compact_config: Option<CompactConfig>,
    pub(super) compact_llm_for_v2: Option<Arc<dyn peri_model::Model>>,
    /// 完成提醒读取实际后台活动。
    pub(super) has_active_background_tasks: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

pub(super) fn configure_stage(
    mut builder: StageContextBuilder,
    dependencies: StageDependencies,
) -> StageContextBuilder {
    let StageDependencies {
        goal_controller,
        context_budget,
        compact_config,
        compact_llm_for_v2,
        has_active_background_tasks,
    } = dependencies;
    if let Some(controller) = goal_controller {
        builder = builder.with_goal_controller(controller);
    }
    if let Some(budget) = context_budget {
        builder = builder.with_context_budget(budget);
    }
    if let Some(cc) = compact_config {
        builder = builder.with_compact_config(cc);
    }
    if let Some(llm) = compact_llm_for_v2 {
        builder = builder.with_compact_llm(llm);
    }
    if let Some(probe) = has_active_background_tasks {
        builder = builder.with_background_activity(probe);
    }
    builder
}
