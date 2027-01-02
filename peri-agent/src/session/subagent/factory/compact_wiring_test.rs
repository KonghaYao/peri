//! 子链装配：compact 配置 / 预算 / 摘要模型进入 StageContext 与子会话 host。

use super::context::build_subagent_session_v2;
use crate::agent::{CompactConfig, ContextBudget};
use crate::middleware::chain::MiddlewareChain;
use crate::session::subagent::types::{
    SubagentChainAssembler, SubagentChainContext, SubagentLlmSource,
};
use crate::session::FrozenContext;
use crate::tools::BaseTool;
use peri_acp_types::store::InheritedContext;
use peri_model::{Model, ModelCapabilities, ModelRequest, ModelResult, ModelStream};
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

struct WindowModel(Option<u32>);

#[async_trait::async_trait]
impl Model for WindowModel {
    fn capabilities(&self) -> ModelCapabilities {
        ModelCapabilities::default()
    }

    fn context_window(&self) -> Option<u32> {
        self.0
    }

    async fn stream(
        &self,
        _request: ModelRequest,
        _cancellation: CancellationToken,
    ) -> ModelResult<ModelStream> {
        unreachable!("装配测试不调用模型")
    }
}

struct EmptyAssembler;

impl SubagentChainAssembler for EmptyAssembler {
    fn assemble(&self, _context: &SubagentChainContext) -> MiddlewareChain {
        MiddlewareChain::new()
    }
}

#[tokio::test]
async fn child_stage_context_and_host_receive_compact_policy() {
    let child_id = uuid::Uuid::now_v7().to_string();
    let config = CompactConfig {
        async_compact_threshold: 0.42,
        ..CompactConfig::default()
    };
    let budget =
        ContextBudget::new(2_048).with_async_compact_threshold(config.async_compact_threshold);
    let child_model: Arc<dyn Model> = Arc::new(WindowModel(Some(2_048)));
    let summary_model: Arc<dyn Model> = Arc::new(WindowModel(Some(2_048)));
    let tools: Vec<Arc<dyn BaseTool>> = Vec::new();

    let (session, v2_ctx) = build_subagent_session_v2(
        "/tmp".into(),
        FrozenContext::builder().build(),
        CancellationToken::new(),
        child_id.clone(),
        None,
        None,
        InheritedContext::default(),
        Vec::new(),
        SubagentLlmSource::model(child_model, "child-model"),
        Arc::new(EmptyAssembler),
        tools,
        Arc::new(|_| true),
        None,
        Vec::new(),
        None,
        None,
        None,
        None,
        Some(config.clone()),
        Some(budget),
        Some(Arc::clone(&summary_model)),
        Some(crate::session::subagent::v2_bridge::agent_id_from_child_thread(&child_id)),
        None,
    )
    .await
    .expect("build_subagent_session_v2 应成功");

    assert_eq!(
        v2_ctx.context.compact.compact_config.as_ref(),
        Some(&config),
        "StageContext 必须携带 compact_config"
    );
    let ctx_budget = v2_ctx
        .context
        .compact
        .context_budget
        .as_ref()
        .expect("StageContext 必须携带 context_budget");
    assert_eq!(ctx_budget.context_window, 2_048);
    assert_eq!(ctx_budget.async_compact_threshold, 0.42);
    let ctx_llm = v2_ctx
        .context
        .compact
        .compact_llm
        .as_ref()
        .expect("StageContext 必须携带 compact_llm");
    assert!(
        Arc::ptr_eq(ctx_llm, &summary_model),
        "compact_llm 必须使用注入的摘要模型"
    );

    let host = session
        .subagent_host()
        .expect("子会话必须挂载 SubagentHost");
    assert_eq!(
        host.compact_config.as_ref(),
        Some(&config),
        "子会话 host 必须携带 compact_config 供嵌套子代理继承"
    );
    assert_eq!(
        host.context_window,
        Some(2_048),
        "子会话 host 必须携带自己的有效窗口"
    );
    let host_llm = host
        .compact_llm
        .as_ref()
        .expect("子会话 host 必须携带 compact_llm");
    assert!(Arc::ptr_eq(host_llm, &summary_model));
}
