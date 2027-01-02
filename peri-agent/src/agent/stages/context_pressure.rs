//! 以实际可见请求视图补齐 provider usage 之间的增长及冷启动预算。

use crate::agent::stages::StageContext;
use crate::error::AgentResult;
use crate::tools::BaseTool;
use std::sync::Arc;

fn visible_tools(ctx: &StageContext) -> Vec<Arc<dyn BaseTool>> {
    ctx.runtime
        .tools
        .read()
        .values()
        .filter(|tool| tool.is_direct() && tool.visible_to_model())
        .cloned()
        .collect()
}

pub(crate) fn refresh(ctx: &StageContext) -> AgentResult<bool> {
    // 视图只依赖 transcript 内容与 provider 能力：修订未变时复用上一次渲染结果。
    let messages = {
        let transcript = ctx.session.transcript.read();
        let capabilities = ctx.runtime.llm.provider_capabilities();
        ctx.model_view.view(&transcript, &capabilities)?
    };
    let tools = visible_tools(ctx);
    let tool_refs: Vec<_> = tools.iter().map(|tool| tool.as_ref()).collect();
    let estimate = ctx
        .runtime
        .llm
        .estimate_request_tokens(&messages, &tool_refs);
    Ok(ctx
        .compact
        .token_tracker
        .write()
        .refresh_preflight(estimate))
}

/// 请求中不可被压缩移除的固定前缀估算：基础 system、env、外部指令与 direct 工具定义，
/// 加上 pin 阶段绑定的动态 system 贡献补差（`prompt_suffix_tokens`）。
/// 压缩只替换历史消息，固定前缀高于比例阈值时无法靠压缩把上下文压回阈值以下。
pub(crate) fn fixed_prefix_tokens(ctx: &StageContext) -> u64 {
    let tools = visible_tools(ctx);
    let tool_refs: Vec<_> = tools.iter().map(|tool| tool.as_ref()).collect();
    ctx.runtime
        .llm
        .estimate_request_tokens(&[], &tool_refs)
        .saturating_add(ctx.compact.token_tracker.read().prompt_suffix_tokens())
}
