//! ACP stage assembly and plugin compact hooks.
use crate::session::executor;
use peri_agent::session::exec::executor_helpers::StageBuildFn;
use std::sync::Arc;

pub(super) fn build_stage_bridge(
    ctx: &executor::SessionContext,
    langfuse_hooks: Option<&executor::LangfuseHooks>,
    _task_spawner: crate::host::task_scope::HostTaskSpawner,
) -> StageBuildFn {
    let ctx_for_stage = ctx.clone();
    let bridge_factory_for_stage: Option<
        Arc<dyn Fn() -> Arc<dyn peri_agent::agent::LangfuseBridgeLike> + Send + Sync>,
    > = langfuse_hooks.map(|h| {
        let bf = Arc::clone(&h.bridge_factory);
        let provider_display = ctx_for_stage.provider_name.clone();
        Arc::new(move || {
            bf(provider_display.clone(), None)
                .expect("stage bridge_factory: hooks 存在时 bridge 构造必须成功")
        }) as Arc<dyn Fn() -> Arc<dyn peri_agent::agent::LangfuseBridgeLike> + Send + Sync>
    });
    Arc::new(move |sbr| {
        crate::host::stage_builder::build_stage_context(
            &ctx_for_stage,
            &peri_middlewares::assembly::ProductionChainAssembler, // ZST 装配器
            sbr.cached_llm.as_ref(),
            sbr.frozen_session,
            sbr.event_handler,
            sbr.agent_overrides,
            sbr.preload_skills,
            sbr.child_handler_factory,
            sbr.auxiliary_model,
            sbr.thread_persistence,
            sbr.goal_controller,
            sbr.task_manager,
            sbr.on_bg_complete,
            bridge_factory_for_stage.clone(),
        )
    })
}
