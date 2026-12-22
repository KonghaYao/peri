//! StageContext 的可选运行依赖；按原 builder 顺序逐项注入。
use crate::agent::stages::StageContextBuilder;
use crate::agent::token::ContextBudget;
use crate::session::exec::stage_builder::StageBuildInput;
use peri_acp_types::compact::CompactConfig;
use peri_acp_types::goal::GoalController;
use peri_acp_types::session::SessionInbox;
use std::sync::Arc;

pub(super) struct StageDependencies {
    pub(super) goal_controller: Option<Arc<dyn GoalController>>,
    pub(super) context_budget: Option<ContextBudget>,
    pub(super) compact_config: Option<CompactConfig>,
    pub(super) compact_llm_for_v2: Option<Arc<dyn peri_model::Model>>,
    pub(super) async_compact: bool,
    pub(super) idle_inbox: Option<Arc<SessionInbox>>,
    pub(super) idle_should_wait: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// 完成提醒可见的后台活动事实；与 `idle_should_wait` 分开，避免 coordinator
    /// 的 turn 退出策略影响 Todo/Goal。
    pub(super) has_active_background_tasks: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}

pub(super) fn configure_stage(
    mut builder: StageContextBuilder,
    input: &StageBuildInput,
    dependencies: StageDependencies,
) -> StageContextBuilder {
    let StageDependencies {
        goal_controller,
        context_budget,
        compact_config,
        compact_llm_for_v2,
        async_compact,
        idle_inbox,
        idle_should_wait,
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
    builder = builder.with_async_compact(async_compact);
    if idle_inbox.is_some() {
        builder = builder.with_idle_waiting();
    }
    if let Some(probe) = idle_should_wait {
        builder = builder.with_idle_should_wait(probe);
    }
    if let Some(probe) = has_active_background_tasks {
        builder = builder.with_background_activity(probe);
    }
    if let Some(flag) = input.idle_suspended_flag.clone() {
        builder = builder.with_idle_suspended_flag(flag);
    }

    // 注入 compact plugin hook 回调（hook_groups 非空时 ACP 装配点构造闭包）
    if let Some(hook) = &input.compact_pre_hook {
        builder = builder.with_compact_pre_hook(Arc::clone(hook));
    }
    if let Some(hook) = &input.compact_post_hook {
        builder = builder.with_compact_post_hook(Arc::clone(hook));
    }

    builder
}
