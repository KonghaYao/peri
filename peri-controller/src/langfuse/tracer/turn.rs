//! Turn 生命周期编排；全部观测同步入队后才返回最终 flush 任务。

use crate::langfuse::tracer::event_builder::VERSION;

use crate::langfuse::tracer::turn_fallback::GenerationFallbackStatus;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::types::{EventBody, ObservationLevel, TraceBody};
use langfuse_client::{IngestionEvent, LangfuseError, ObservationBody, ObservationType};
use peri_acp_types::session::AttemptTelemetryOutcome;

/// turn 尾部 flush 失败的结构化诊断（契约 §3.6）。
///
/// 只记录终态分类与交付计数：不带事件正文、input/output、服务端响应或凭据。待交付积压
/// （`Pending`/`PersistedPending`/`DeliveryIncomplete`）与无事件身份的准备失败都必须照实
/// 记录，不能被当成"发送成功"或吞掉。
fn warn_flush_failure(trace_id: &str, error: &LangfuseError) {
    let (kind, counts, failed_snapshots) = match error {
        LangfuseError::Pending { counts } => ("pending", Some(counts), 0),
        LangfuseError::PersistedPending { counts } => ("persisted_pending", Some(counts), 0),
        LangfuseError::DeliveryIncomplete { counts } => ("delivery_incomplete", Some(counts), 0),
        LangfuseError::SnapshotPreparationFailed {
            failed_snapshots,
            counts,
        } => ("prepare_failed", Some(counts), *failed_snapshots),
        _ => ("failed", None, 0),
    };
    match counts {
        Some(counts) => tracing::warn!(
            trace_id = %trace_id,
            kind,
            pending_events = counts.pending_events,
            persisted_pending_events = counts.persisted_pending_events,
            failed_events = counts.failed_events,
            cleanup_pending_objects = counts.cleanup_pending_objects,
            active_tasks = counts.active_tasks,
            failed_snapshots,
            "langfuse: session flush did not confirm delivery"
        ),
        None => tracing::warn!(trace_id = %trace_id, "langfuse: session flush failed"),
    }
}

impl LangfuseTracer {
    /// 开始时只登记关联属性。根 span 和 agent-run 同时在轮次结束时入队。
    /// Session 分组由观测的 session_id 属性承载。
    pub fn on_turn_start(&mut self, input: &str) {
        // 先发布采样轮次的共享属性，再开放 sid 查找，避免并发指标读到一半的登记。
        let sampled = self.sampling.should_emit(&self.trace_id, &self.session_id);
        if sampled {
            self.session
                .turn_traces()
                .register_attributes(&self.turn_root());
        }
        // 未采样仍登记 trace，指标没有父观测，也不缓存用户输入。
        let parent = sampled.then(|| self.trace_id.clone());
        self.session
            .turn_traces()
            .register(&self.session_id, &self.trace_id, parent.as_deref());

        if !sampled {
            return;
        }

        let start_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        tracing::info!(
            trace_id = %self.trace_id,
            agent_obs_id = %self.agent_observation_id,
            "langfuse: on_trace_start called"
        );

        self.agent_start_time = Some(start_time);
        self.turn_content
            .start(input, self.config.batch_max_event_bytes);
    }

    fn turn_root(&self) -> TraceBody {
        TraceBody {
            id: Some(self.trace_id.clone()),
            user_id: self.user_id.clone(),
            name: Some(format!("turn {}", self.trace_id)),
            session_id: Some(self.session_id.clone()),
            version: Some(VERSION.to_string()),
            metadata: self.trace_metadata(serde_json::Map::new()),
            tags: self.trace_tags(),
            ..Default::default()
        }
    }

    // 根节点承担整棵树的关联。转义或输入输出合计超限时，保留无正文父节点并显式诊断。
    fn enqueue_parent(&self, mut event: IngestionEvent) {
        if event.exceeds_raw_limit(self.config.batch_max_event_bytes) {
            tracing::warn!(target: "langfuse::drop", trace_id = %self.trace_id,
                "turn parent exceeds event limit, omitting input and output");
            match &mut event {
                IngestionEvent::TraceCreate { body, .. } => {
                    body.input = None;
                    body.output = None;
                }
                IngestionEvent::ObservationCreate { body, .. } => {
                    body.input = None;
                    body.output = None;
                }
                IngestionEvent::EventCreate { body, .. } => {
                    // 明确清空继承的阶段内容，不能把队列统计当作用户问题。
                    body.input = Some(serde_json::Value::Null);
                    body.output = Some(serde_json::Value::Null);
                }
                _ => unreachable!("only turn parents and their result pass this boundary"),
            }
        }
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event,
            &self.trace_id,
            "turn parent",
        );
    }

    fn emit_turn_parents(&mut self, outcome: Option<&AttemptTelemetryOutcome>, error_class: &str) {
        let Some(start_time) = self.agent_start_time.take() else {
            return;
        };
        let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        let (input, answer) = self.turn_content.finish();
        let input = input.map(serde_json::Value::String);
        let (output, level) = match outcome {
            Some(AttemptTelemetryOutcome::Completed) => {
                (answer.map(serde_json::Value::String), None)
            }
            Some(AttemptTelemetryOutcome::Failed { failure }) => (
                Some(crate::langfuse::tracer::turn_error::failure_output(
                    failure,
                    error_class,
                )),
                Some(ObservationLevel::Error),
            ),
            Some(AttemptTelemetryOutcome::Stopped { .. }) | None => {
                (None, Some(ObservationLevel::Warning))
            }
        };
        let status_message = level.as_ref().map(|_| error_class.to_owned());
        self.enqueue_parent(IngestionEvent::TraceCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time.clone(),
            body: TraceBody {
                timestamp: Some(start_time.clone()),
                input: input.clone(),
                output: output.clone(),
                ..self.turn_root()
            },
            metadata: None,
        });
        self.enqueue_parent(IngestionEvent::ObservationCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time.clone(),
            body: ObservationBody {
                id: Some(self.agent_observation_id.clone()),
                trace_id: Some(self.trace_id.clone()),
                r#type: ObservationType::Agent,
                name: Some("agent-run".to_string()),
                start_time: Some(start_time),
                end_time: Some(end_time.clone()),
                input: input.clone(),
                output: output.clone(),
                level,
                status_message,
                metadata: Some(serde_json::json!({"attempt_id": self.attempt_id.as_str()})),
                parent_observation_id: Some(self.trace_id.clone()),
                session_id: Some(self.session_id.clone()),
                version: Some(VERSION.to_string()),
                ..Default::default()
            },
            metadata: None,
        });
        // 先到达的阶段观测可能被接收端用作 trace 的默认内容。结果时点晚于
        // 这些阶段，因而能按字段版本写回真实对话；不篡改两个父节点的开始时间。
        if let Some(outcome) = outcome {
            let state = match outcome {
                AttemptTelemetryOutcome::Completed => "completed",
                AttemptTelemetryOutcome::Stopped { .. } => "stopped",
                AttemptTelemetryOutcome::Failed { .. } => "failed",
            };
            self.enqueue_parent(IngestionEvent::EventCreate {
                id: crate::langfuse::tracer::event_builder::new_uuid(),
                timestamp: end_time.clone(),
                body: EventBody {
                    id: Some(crate::langfuse::tracer::event_builder::new_uuid()),
                    trace_id: Some(self.trace_id.clone()),
                    name: Some(EventBody::TRACE_RESULT.into()),
                    start_time: Some(end_time),
                    parent_observation_id: Some(self.agent_observation_id.clone()),
                    input: Some(input.unwrap_or_default()),
                    output: Some(output.unwrap_or_default()),
                    metadata: Some(
                        serde_json::json!({"attempt_id":self.attempt_id.as_str(), "outcome":state}),
                    ),
                    version: Some(VERSION.to_string()),
                    ..Default::default()
                },
                metadata: None,
            });
        }
    }

    /// 对话轮次结束：导出完整 agent-run Observation，并强制 flush。
    ///
    /// \[不变量\] 这是 Tracer 唯一的 async 路径（最终 flush）。所有其他事件
    /// 均通过 session.try_add() 同步入队，保证顺序。tokio::spawn 使 flush 异步化，
    /// 不阻塞调用方。
    ///
    /// ErrorEvent 机制：当轮次以 error 结束时，始终发送 ErrorTurn event
    /// （即使该轮次未被采样），确保错误可观测。错误是"时点标记"而非一段
    /// 工作区间，故用 Event 类型（无 end_time 语义），不产生误导性的 0ms span。
    #[must_use]
    pub fn on_turn_end(&mut self, outcome: AttemptTelemetryOutcome) -> tokio::task::JoinHandle<()> {
        use std::sync::Arc;

        // 后台任务的事件桥仍持有原 tracer。保留该子树的观测与指标归属，
        // 其余登记按 trace 匹配清理，不误删后一 turn。
        let running = self.subagent.running_background_agents();
        self.session
            .turn_traces()
            .clear_trace_except(&self.trace_id, &running);

        let fallback_status = GenerationFallbackStatus::for_outcome(&outcome);
        let failure = fallback_status.failure;
        let error_class = failure
            .map(crate::langfuse::tracer::turn_error::failure_error_class)
            .or_else(|| {
                self.last_error_class
                    .take()
                    .map(|reason| reason.to_string())
            })
            .unwrap_or_else(|| fallback_status.error_class.clone());
        let is_error = failure.is_some();

        // 同步提交两个完整父节点，先于收尾时补发的子观测和错误事件。
        let sampled = self.sampling.should_emit(&self.trace_id, &self.session_id);
        if sampled {
            self.emit_turn_parents(Some(&outcome), &error_class);
        }
        self.close_stage_parents(&running);
        self.close_abandoned_generations(&fallback_status, &error_class, |agent| {
            !running.contains(agent)
        });

        // 先 flush tools batch，发出 batch span + 所有工具 span
        let flush = self.tool_batch.flush();
        self.emit_tools_flush(flush);

        // 前台与异常观测在此收尾；后台任务的工具批次及调用关联保留至各自的 Stop。
        let closed_list = self.subagent.cleanup_parent_end(&running);
        for closed in closed_list {
            self.emit_subagent_close(closed);
        }

        let emit_error = is_error && self.config.error_span_always;
        if emit_error {
            self.emit_error_turn(sampled, failure, &error_class);
        }
        self.sampling.cleanup_turn(&self.trace_id);
        if !sampled && !emit_error {
            return tokio::spawn(async {});
        }
        let session = Arc::clone(&self.session);
        let trace_id = self.trace_id.clone();

        // 最终 flush 保持 fire-and-forget（不阻塞执行管线；pump_done 已先行发出），
        // 常驻进程（TUI/ACP server）无需等待；短生命周期进程由调用方显式 flush。
        tokio::spawn(async move {
            if let Err(error) = session.flush().await {
                warn_flush_failure(&trace_id, &error);
            }
        })
    }
}

impl Drop for LangfuseTracer {
    fn drop(&mut self) {
        // 最后一个桥已释放，不会再有 Stop。只同步入队，排空和关闭仍归部署 owner。
        if !std::thread::panicking() {
            self.emit_turn_parents(None, "lifecycle_incomplete");
            for closed in self.subagent.cleanup_turn_end() {
                self.emit_subagent_close(closed);
            }
        }
        self.session.turn_traces().retire_trace(&self.trace_id);
    }
}
