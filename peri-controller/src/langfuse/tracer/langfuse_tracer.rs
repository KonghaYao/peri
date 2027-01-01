//! Langfuse tracer.

use super::turn_content::TurnContent;
use super::{
    fmt, new_uuid, now_rfc3339, try_add_or_warn_via_session, AttemptErrorReason, Debug, EventBody,
    Formatter, IngestionEvent, LangfuseConfig, LangfuseSessionLike, ObservationLevel, StageHandle,
    VERSION,
};

pub struct LangfuseTracer {
    pub(crate) session: std::sync::Arc<dyn LangfuseSessionLike>,
    /// Langfuse session_id = 会话的 thread_id，用于在 Langfuse UI 中按会话分组
    pub(crate) session_id: String,
    /// 当前对话轮次的 Trace ID（提前生成，所有观测对象共享）
    ///
    /// [不变量] trace_id 在 new() 时一次性生成，整个 turn 内所有事件共享，
    /// 禁止重新生成（会破坏 Langfuse 层级）。
    pub(crate) trace_id: String,
    pub(crate) attempt_id: peri_acp_types::identity::AttemptId,
    /// 主 Agent Observation 的 ID
    pub(crate) agent_observation_id: String,
    /// 配置（采样率、ErrorSpan 策略等）
    pub(crate) config: LangfuseConfig,
    /// 自定义 user 维度（来自 LANGFUSE_USER_ID 或 settings.json）
    pub(crate) user_id: Option<String>,
    // 7 个子对象
    pub(crate) sampling: crate::langfuse::tracer::sampling::SamplingDecider,
    pub(crate) stages: crate::langfuse::tracer::stages::StageSpans,
    pub(crate) middleware: crate::langfuse::tracer::middleware::MiddlewareTracer,
    pub(crate) generation: crate::langfuse::tracer::generation::GenerationTracker,
    pub(crate) tool_batch: crate::langfuse::tracer::tool_batch::ToolBatch,
    pub(crate) subagent: crate::langfuse::tracer::registry::SubagentRegistry,
    pub(crate) compactions:
        std::collections::HashMap<String, (crate::langfuse::tracer::compact::CompactSpan, String)>,
    /// 乱序场景:gate 重放的 StageStarted 产生的 stage handle
    /// (StageStarted 被注册闸门缓存后重放,bridge 的 active_stage 收不到;
    /// StageEnded 分支查 active_stage 失败时到此处领取)
    pub(crate) replayed_stage_handles: std::collections::HashMap<String, StageHandle>,
    /// 标记实际执行过压缩的阶段，跨 agent 交错时按具体 span 关闭。
    pub(crate) compact_stages: std::collections::HashSet<String>,
    /// agent-run observation 的开始时间（推迟到 on_turn_end 创建时设置）
    pub(crate) agent_start_time: Option<String>,
    /// 仅主 agent 的本轮可见输入和最终答复，收尾时释放。
    pub(crate) turn_content: TurnContent,
    /// 最近一次 AttemptError 的稳定分类；原始错误正文绝不写入 Langfuse。
    pub(crate) last_error_class: Option<AttemptErrorReason>,
}

impl LangfuseTracer {
    /// 从共享 Session + 配置构造 per-turn Tracer
    #[must_use]
    pub fn new(
        session: std::sync::Arc<dyn LangfuseSessionLike>,
        session_id: String,
        config: LangfuseConfig,
    ) -> Self {
        Self::new_with_attempt_id(
            session,
            session_id,
            peri_acp_types::identity::AttemptId::new(),
            config,
        )
    }

    #[must_use]
    pub fn new_with_attempt_id(
        session: std::sync::Arc<dyn LangfuseSessionLike>,
        session_id: String,
        attempt_id: peri_acp_types::identity::AttemptId,
        config: LangfuseConfig,
    ) -> Self {
        let rate = config.trace_sampling;
        let user_id = config.user_id.clone();
        Self {
            session,
            session_id,
            attempt_id,
            trace_id: uuid::Uuid::now_v7().to_string(),
            agent_observation_id: uuid::Uuid::now_v7().to_string(),
            config,
            user_id,
            sampling: crate::langfuse::tracer::sampling::SamplingDecider::new(rate),
            stages: crate::langfuse::tracer::stages::StageSpans::new(),
            middleware: crate::langfuse::tracer::middleware::MiddlewareTracer::new(),
            generation: crate::langfuse::tracer::generation::GenerationTracker::new(),
            tool_batch: crate::langfuse::tracer::tool_batch::ToolBatch::new(),
            subagent: crate::langfuse::tracer::registry::SubagentRegistry::new(),
            compactions: Default::default(),
            replayed_stage_handles: std::collections::HashMap::new(),
            compact_stages: Default::default(),
            agent_start_time: None,
            turn_content: TurnContent::default(),
            last_error_class: None,
        }
    }

    // ── Turn 生命周期 ──────────────────────────────────────────────────────

    /// trace 级 metadata：内部字段优先，`LANGFUSE_METADATA` 只补充未被占用的键。
    ///
    /// 配置来自环境且不解释内容，因此不允许它静默覆盖 Peri 自己的字段（例如未采样
    /// 错误 trace 的 `synthetic_error`/`error_class`）。两侧都为空时保持 `None`。
    pub(crate) fn trace_metadata(
        &self,
        internal: serde_json::Map<String, serde_json::Value>,
    ) -> Option<serde_json::Value> {
        if internal.is_empty() && self.config.metadata.is_empty() {
            return None;
        }
        let mut metadata = internal;
        for (key, value) in &self.config.metadata {
            metadata.entry(key.clone()).or_insert_with(|| value.clone());
        }
        Some(serde_json::Value::Object(metadata))
    }

    /// trace 级 tags：配置为空时保持 `None`，不上报空数组。
    pub(crate) fn trace_tags(&self) -> Option<Vec<String>> {
        (!self.config.tags.is_empty()).then(|| self.config.tags.clone())
    }

    /// AttemptError 事件：仅捕获稳定枚举分类，避免将 provider/tool 错误正文上报。
    pub fn on_turn_error(&mut self, reason: AttemptErrorReason) {
        self.last_error_class = Some(reason);
    }

    // ── 其他 langfuse v2 事件 ───────────────────────────────────────────────

    /// AI 推理内容 chunk
    pub fn on_ai_reasoning_chunk(&mut self, agent_id: &str, text: &str) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        // 首个分片即该 generation 的 completion 起点；同一 generation 只记第一次。
        self.generation
            .mark_completion_start(agent_id, now_rfc3339());
        tracing::debug!(
            target: "langfuse::tracer",
            trace_id = %self.trace_id,
            text_len = text.len(),
            "ai_reasoning_chunk"
        );
    }

    /// 预算阈值命中：创建 Langfuse Event（Warning 级别），含阈值、百分比、token 用量
    pub fn on_budget_threshold_hit(
        &mut self,
        threshold: &str,
        pct: f64,
        tokens_in: u64,
        tokens_out: u64,
    ) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }

        let event_body = EventBody {
            id: Some(new_uuid()),
            trace_id: Some(self.trace_id.clone()),
            name: Some("budget-threshold-hit".to_string()),
            start_time: Some(now_rfc3339()),
            input: Some(serde_json::json!({
                "threshold": threshold,
                "current_pct": pct,
                "tokens_in": tokens_in,
                "tokens_out": tokens_out,
            })),
            output: None,
            metadata: Some(serde_json::json!({
                "event_type": "budget_warning",
                "severity": threshold,
            })),
            level: Some(ObservationLevel::Warning),
            status_message: None,
            version: Some(VERSION.to_string()),
            environment: None,
            parent_observation_id: Some(self.agent_observation_id.clone()),
        };
        let event = IngestionEvent::EventCreate {
            id: new_uuid(),
            timestamp: now_rfc3339(),
            body: event_body,
            metadata: None,
        };
        try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "BudgetThresholdHit EventCreate",
        );
    }

    /// langfuse v2：Session 级别事件
    pub fn on_session_start(&mut self, _frozen_summary: &serde_json::Value) {
        tracing::debug!(
            target: "langfuse::tracer",
            session_id = %self.session_id,
            "on_session_start（stub）"
        );
    }
}

impl Debug for LangfuseTracer {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LangfuseTracer")
            .field("session_id", &self.session_id)
            .field("trace_id", &self.trace_id)
            .field("agent_observation_id", &self.agent_observation_id)
            .field("user_id_present", &self.user_id.is_some())
            .field("active_compactions", &self.compactions.len())
            .field("agent_start_time_present", &self.agent_start_time.is_some())
            .field("agent_input_present", &self.turn_content.has_input())
            .field("last_error_class_present", &self.last_error_class.is_some())
            .finish_non_exhaustive()
    }
}
