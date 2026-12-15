//! 冻结 prompt 与 skills 的生产槽位投影。
use super::AssemblyContext;
use crate::skills::SkillsMiddleware;
use crate::subagent::SkillPreloadMiddleware;
use crate::AgentsMdMiddleware;
use peri_agent::middleware::chain::MiddlewareChain;

pub(super) fn add_agents_md(ctx: &AssemblyContext, chain: &mut MiddlewareChain) {
    let AssemblyContext {
        frozen_claude_md,
        frozen_claude_local_md,
        ..
    } = ctx;
    // 准入快照始终是初始事实。主链的 live contribution 只在已提交的 Full
    // Compact 后由可信 workspace provider 更新；不会重建工具面或回落宿主读盘。
    // M4：main / local 是独立输入，任一非空都贡献（local-only 也要贡献）；
    // None（不可得）与 Some("")（显式空快照）都不贡献，但不是「重新扫描」的授权。
    let mut mw = AgentsMdMiddleware::new()
        .with_frozen_parts(frozen_claude_md.clone(), frozen_claude_local_md.clone());
    if let Some(pool) = ctx.mcp_pool.clone().filter(|_| {
        peri_agent::session::factory::project_instruction_refresh_allowed(
            &ctx.meta_harness_disabled,
        )
    }) {
        mw = mw.with_live_refresh(ctx.session_id.clone(), pool);
    }
    chain.add(Box::new(mw));
}

pub(super) fn add_skills(ctx: &AssemblyContext, chain: &mut MiddlewareChain) {
    let AssemblyContext {
        frozen_skill_summary,
        ..
    } = ctx;
    // W4b（F2/J5）：技能目录只由 MCP registry 投影——`plugin_skill_roots` /
    // `disable_bundled` 等本地扫描参数已从本中间件删除（它们现在只作为
    // workspace 实例的资源根/关闭位输入，见 `peri-acp/src/host/workspace.rs`）。
    let mut skills_mw = SkillsMiddleware::new().with_mcp_registry(ctx.mcp_skill_registry.clone());
    if let Some(summary) = frozen_skill_summary {
        skills_mw = skills_mw.with_frozen_summary(summary.clone());
    }
    chain.add(Box::new(skills_mw));
}

pub(super) fn add_skill_preload(ctx: &AssemblyContext, chain: &mut MiddlewareChain) {
    let AssemblyContext { preload_skills, .. } = ctx;
    chain.add(Box::new(
        SkillPreloadMiddleware::new(preload_skills.clone())
            .with_mcp_registry(ctx.mcp_skill_registry.clone()),
    ));
}
