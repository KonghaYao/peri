use crate::langfuse::tracer::event_builder::VERSION;
use crate::langfuse::tracer::registry::GateEvent;
use crate::langfuse::tracer::stages::MAIN_AGENT_KEY;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::types::ObservationLevel;
use langfuse_client::{IngestionEvent, SpanBody};
use peri_agent::agent::events::{
    CompactStrategy, CompactTrigger, MiddlewareHook, Stage, StageStatus,
};

impl LangfuseTracer {
    // ── Compact 事件 ────────────────────────────────────────────────────────

    pub fn on_compact_start(&mut self, strategy: CompactStrategy, trigger: CompactTrigger) {
        self.on_agent_compact_start(MAIN_AGENT_KEY, strategy, trigger);
    }

    pub(crate) fn on_agent_compact_start(
        &mut self,
        agent_id: &str,
        strategy: CompactStrategy,
        trigger: CompactTrigger,
    ) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        let Some((_, parent)) = self.content_owner(agent_id) else {
            self.subagent.try_gate(GateEvent::CompactStarted {
                agent_id: agent_id.to_owned(),
                strategy,
                trigger,
            });
            return;
        };
        if let Some(stage) = self
            .stages
            .active_handle(agent_id)
            .filter(|stage| stage.stage == Stage::Compact)
        {
            self.compact_stages.insert(stage.span_id.clone());
        }
        let mut span = crate::langfuse::tracer::compact::CompactSpan::new();
        span.on_start(strategy, trigger);
        self.compactions
            .insert(agent_id.to_string(), (span, parent));
    }

    pub fn on_compact_end(&mut self, info: crate::langfuse::tracer::compact::CompactEndInfo) {
        self.on_agent_compact_end(MAIN_AGENT_KEY, info);
    }

    pub(crate) fn on_agent_compact_end(
        &mut self,
        agent_id: &str,
        info: crate::langfuse::tracer::compact::CompactEndInfo,
    ) {
        let Some((mut span, parent)) = self.compactions.remove(agent_id) else {
            if self.sampling.should_emit(&self.trace_id, &self.session_id)
                && self.content_owner(agent_id).is_none()
            {
                self.subagent.try_gate(GateEvent::CompactEnded {
                    agent_id: agent_id.to_owned(),
                    info: Box::new(info),
                });
            }
            return;
        };
        let Some(ctx) = span.on_end() else {
            return;
        };
        let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        let duration_ms = calculate_duration_ms(&ctx.start_time, &end_time);

        // 保留旧版 Micro 事件名称，当前异步压缩统一记录为 compact。
        let span_name = match ctx.strategy {
            CompactStrategy::Micro => "micro-compact",
            _ => "compact",
        };

        // 已提交的压缩收益仍要保留，后续 Full 失败由 Warning 标出。
        let partial_failure = matches!(
            info.outcome.as_deref(),
            Some("MicroAppliedThenFullFailed" | "SmartAppliedThenFullFailed")
        );
        let output = if info.is_error {
            serde_json::json!({
                "error_class": "compact_failure",
                "outcome": info.outcome,
                "duration_ms": duration_ms,
                "message": info.error_message,
            })
        } else {
            serde_json::json!({
                "summary": info.summary,
                "files_count": info.files_count,
                "skills_count": info.skills_count,
                "micro_cleared": info.micro_cleared,
                "duration_ms": duration_ms,
                "estimated_tokens_saved": info.estimated_tokens_saved,
                "estimated_tokens_after": info.estimated_tokens_after,
                "full_escalation_reason": info.full_escalation_reason,
                "outcome": info.outcome,
            })
        };
        let level = if info.is_error {
            Some(ObservationLevel::Error)
        } else if partial_failure {
            Some(ObservationLevel::Warning)
        } else {
            None
        };

        let span_body = SpanBody {
            id: Some(ctx.span_id),
            trace_id: Some(self.trace_id.clone()),
            name: Some(span_name.to_string()),
            start_time: Some(ctx.start_time),
            end_time: Some(end_time.clone()),
            input: Some(serde_json::json!({
                "strategy": format!("{:?}", ctx.strategy),
                "trigger": format!("{:?}", ctx.trigger),
                "estimated_tokens_before": info.estimated_tokens_before,
                "cache_hit_rate_before": info.cache_hit_rate_before,
            })),
            output: Some(output),
            metadata: Some(serde_json::json!({
                "strategy": format!("{:?}", ctx.strategy),
                "trigger": format!("{:?}", ctx.trigger),
                "duration_ms": duration_ms,
            })),
            level,
            status_message: None,
            version: Some(VERSION.to_string()),
            environment: None,
            parent_observation_id: Some(parent),
            session_id: Some(self.session_id.clone()),
        };
        let event = IngestionEvent::SpanCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time,
            body: span_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "Compact SpanCreate",
        );
    }

    // ── Stage 5 阶段 Span 事件 ──────────────────────────────────────────────

    /// Stage 开始时分配身份，结束时一次性导出。
    ///
    /// v1 直调路径（无 agent_id 事件来源）：使用固定 `MAIN_AGENT_KEY` slot，
    /// 与 v2 ObserveEvent 路径（按事件 agent_id 隔离）互不干扰。
    pub fn on_stage_start(&mut self, stage: Stage, attempt_id: &str) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        let (handle, replaced) = self.stages.on_stage_start(
            MAIN_AGENT_KEY,
            stage,
            &self.trace_id,
            attempt_id,
            &self.agent_observation_id,
        );
        // 工具批次归属 Act 阶段:ToolStart 先于 StageStarted(Act) 到达时,
        // batch parent 冻结在旧 stage(stage-reason),Act 开始后重挂到 stage-act
        if stage == Stage::Act {
            self.tool_batch.on_act_stage_start(&handle.span_id);
        }
        // 旧 stage 被覆盖:立即补发其合并 SpanCreate。若等待 StageEnded,
        // 乱序/重放丢失会导致 span 永不发送,工具 batch 的 parent 悬空(孤儿 batch)。
        if let Some(old) = replaced {
            self.emit_stage_span_close(&old, StageStatus::Done, None);
        }
    }

    /// 子观测可能已经引用此阶段，即使不足一毫秒也须导出父节点。
    pub(crate) fn on_stage_end(
        &mut self,
        agent_id: &str,
        handle: &crate::langfuse::tracer::stages::StageHandle,
        status: StageStatus,
    ) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        // 在 on_stage_end 清空 active 前捕获 Receive 阶段的 mq_counts，
        // 否则 span body 构造时 active 已为 None，排空计数全部丢失。
        let receive_input = if handle.stage == Stage::Receive {
            self.stages.mq_stats(agent_id).map(|stats| {
                // 排队等待 = Receive 起点 - 本批最早入队时间；无可用时间时显式 null，不补零。
                let queue_wait_ms = stats.oldest_enqueued_at.as_deref().and_then(|enqueued| {
                    let enqueued = chrono::DateTime::parse_from_rfc3339(enqueued).ok()?;
                    let received = chrono::DateTime::parse_from_rfc3339(&handle.start_time).ok()?;
                    Some(
                        received
                            .signed_duration_since(enqueued)
                            .num_milliseconds()
                            .max(0) as u64,
                    )
                });
                serde_json::json!({
                    "messages_drained": {
                        "prompt": stats.prompt,
                        "defer": stats.defer,
                        "info": stats.info,
                        "total": stats.prompt + stats.defer + stats.info,
                    },
                    "queue_wait_ms": queue_wait_ms,
                })
            })
        } else {
            None
        };

        if !self.stages.on_stage_end(agent_id, handle, status) {
            return;
        }

        self.emit_stage_span_close(handle, status, receive_input);

        // Act stage 结束时按 owner flush 对应工具批次，保证每轮工具稳定挂在
        // `stage-act → tool-batch` 下。subagent 也必须逐 Act flush：若一直延迟到
        // AGENT obs 关闭，同一个 batch 会跨多个 Act，并被后续 on_act_stage_start
        // 反复重挂。
        if handle.stage == Stage::Act {
            let flush = match self.subagent.ownership(agent_id) {
                crate::langfuse::tracer::registry::Ownership::Main => Some(self.tool_batch.flush()),
                crate::langfuse::tracer::registry::Ownership::Subagent => {
                    Some(self.subagent.tool_batch_mut(agent_id).flush())
                }
                crate::langfuse::tracer::registry::Ownership::Unknown => None,
            };
            if let Some(flush) = flush {
                self.emit_tools_flush(flush);
            }
        }
    }

    /// 发送 stage 的合并 SpanCreate（含 end_time）。
    ///
    /// 没有实际压缩工作的成功 Compact 阶段仍然省略。
    /// 供 stage 正常结束、覆盖与兜底共用，同一身份最多关闭一次。
    pub(crate) fn emit_stage_span_close(
        &mut self,
        handle: &crate::langfuse::tracer::stages::StageHandle,
        status: StageStatus,
        receive_input: Option<serde_json::Value>,
    ) {
        if !self.stages.close_stage_once(&handle.span_id) {
            return;
        }
        for record in self.stages.take_workflows_for_stage(&handle.span_id) {
            self.emit_workflow_span(record, None);
        }
        // Compact stage：仅在实际执行压缩时才上报 span，
        // 否则跳过空 compact 阶段（无意义的 ~20ms span）
        if handle.stage == Stage::Compact
            && !self.compact_stages.remove(&handle.span_id)
            && status != StageStatus::Error
        {
            return;
        }

        let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        let duration_ms = calculate_duration_ms(&handle.start_time, &end_time);

        let level = match status {
            StageStatus::Error => Some(ObservationLevel::Error),
            _ => Some(ObservationLevel::Default),
        };
        // 合并 SpanCreate + SpanUpdate 为单个 SpanCreate（含 end_time）
        let span_body = SpanBody {
            id: Some(handle.span_id.clone()),
            trace_id: Some(handle.trace_id.clone()),
            name: Some(format!("stage-{:?}", handle.stage).to_lowercase()),
            start_time: Some(handle.start_time.clone()),
            end_time: Some(end_time.clone()),
            input: receive_input,
            output: Some(serde_json::json!({
                "status": format!("{:?}", status),
                "duration_ms": duration_ms,
            })),
            metadata: None,
            level,
            status_message: None,
            version: Some(VERSION.to_string()),
            environment: None,
            parent_observation_id: Some(handle.parent_observation_id.clone()),
            session_id: Some(self.session_id.clone()),
        };
        let event = IngestionEvent::SpanCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time,
            body: span_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "Stage SpanCreate",
        );
    }

    /// 消息队列排空（Receive 阶段）
    pub fn on_mq_drained(
        &mut self,
        agent_id: &str,
        prompt: usize,
        defer: usize,
        info: usize,
        oldest_enqueued_at: Option<String>,
    ) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        self.stages.on_mq_drained(
            agent_id,
            crate::langfuse::tracer::stages::MqDrainedStats {
                prompt,
                defer,
                info,
                oldest_enqueued_at,
            },
        );
    }

    /// Workflow 开始（Act 阶段）
    pub fn on_workflow_start(&mut self, workflow_id: &str, plan: &str) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        self.stages.on_workflow_start(workflow_id, plan);
    }

    /// Workflow 结束（Act 阶段）
    pub fn on_workflow_end(&mut self, workflow_id: &str, agents_spawned: usize, tool_calls: usize) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        let record = match self
            .stages
            .on_workflow_end(workflow_id, agents_spawned, tool_calls)
        {
            Some(r) => r,
            None => return,
        };
        self.emit_workflow_span(
            record.start,
            Some((record.agents_spawned, record.tool_calls)),
        );
    }

    fn emit_workflow_span(
        &self,
        record: crate::langfuse::tracer::stages::WorkflowStartRecord,
        stats: Option<(usize, usize)>,
    ) {
        let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        let incomplete = stats.is_none();
        let output = match stats {
            Some((agents_spawned, tool_calls)) => serde_json::json!({
                "agents_spawned": agents_spawned,
                "tool_calls": tool_calls,
            }),
            None => serde_json::json!({"error_class": "lifecycle_incomplete"}),
        };
        let span_body = SpanBody {
            id: Some(record.span_id),
            trace_id: Some(record.trace_id),
            name: Some(format!("workflow-{}", record.workflow_id)),
            start_time: Some(record.start_time),
            end_time: Some(end_time.clone()),
            input: Some(serde_json::json!({"plan": record.plan})),
            output: Some(output),
            metadata: incomplete.then(|| {
                serde_json::json!({
                    "incomplete": true,
                    "terminal_source": "stage_close_fallback",
                })
            }),
            level: incomplete.then_some(ObservationLevel::Warning),
            status_message: incomplete.then(|| "lifecycle_incomplete".to_string()),
            version: Some(VERSION.to_string()),
            environment: None,
            parent_observation_id: Some(record.parent_observation_id),
            session_id: Some(self.session_id.clone()),
        };
        let event = IngestionEvent::SpanCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time,
            body: span_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "Workflow SpanCreate",
        );
    }

    // ── 中间件链事件 ────────────────────────────────────────────────────────

    /// 中间件开始：注册 span（SpanCreate 延迟到 on_middleware_end 发送）
    pub fn on_middleware_start(&mut self, name: &str, hook: MiddlewareHook) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        let _handle = self.middleware.on_start(name, hook);
        // SpanCreate 延迟到 on_middleware_end：仅在 duration > 0 时发送
    }

    /// 中间件结束：若 duration > 0 则发送 SpanCreate（合并 start+end），否则静默跳过。
    /// 大多数中间件执行时间 < 1ms，跳过可大幅减少噪音 span。
    pub(crate) fn on_middleware_end(
        &mut self,
        handle: &crate::langfuse::tracer::middleware::MiddlewareSpanHandle,
        status: StageStatus,
        error: Option<String>,
    ) {
        if !self.sampling.should_emit(&self.trace_id, &self.session_id) {
            return;
        }
        let record = match self.middleware.on_end(handle, status, error) {
            Some(r) => r,
            None => return,
        };

        let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        let duration_ms = calculate_duration_ms(&record.start_time, &end_time);

        // 0ms middleware span 不上报（绝大多数中间件 < 1ms）
        if duration_ms == 0 {
            return;
        }

        let level = match record.status {
            StageStatus::Error => Some(ObservationLevel::Error),
            _ => Some(ObservationLevel::Default),
        };
        let output_json = serde_json::json!({
            "hook": format!("{:?}", record.hook),
            "status": format!("{:?}", record.status),
            "duration_ms": duration_ms,
            "error_class": record.is_error.then_some("middleware_failure"),
        });
        let span_body = SpanBody {
            id: Some(record.span_id),
            trace_id: Some(self.trace_id.clone()),
            name: Some(format!("mw-{}", record.name)),
            start_time: Some(record.start_time),
            end_time: Some(end_time.clone()),
            input: None,
            output: Some(output_json),
            metadata: None,
            level,
            status_message: record.is_error.then_some("middleware_failure".to_string()),
            version: Some(VERSION.to_string()),
            environment: None,
            parent_observation_id: Some(self.agent_observation_id.clone()),
            session_id: Some(self.session_id.clone()),
        };
        let event = IngestionEvent::SpanCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time,
            body: span_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "Middleware SpanCreate",
        );
    }
}

/// 计算两 RFC3339 时间戳之间的毫秒差。
/// parse 失败时返回 0（保守：不上报 0ms span）。
fn calculate_duration_ms(start: &str, end: &str) -> u64 {
    use chrono::TimeZone;
    let s = chrono::DateTime::parse_from_rfc3339(start).unwrap_or_else(|_| {
        chrono::Utc
            .timestamp_opt(0, 0)
            .single()
            .expect("the Unix epoch is a valid UTC timestamp")
            .into()
    });
    let e = chrono::DateTime::parse_from_rfc3339(end).unwrap_or_else(|_| {
        chrono::Utc
            .timestamp_opt(0, 0)
            .single()
            .expect("the Unix epoch is a valid UTC timestamp")
            .into()
    });
    let dur = e.signed_duration_since(s);
    dur.num_milliseconds().max(0) as u64
}
