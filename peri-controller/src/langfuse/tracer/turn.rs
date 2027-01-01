//! Turn 生命周期编排；全部观测同步入队后才返回最终 flush 任务。

use crate::langfuse::tracer::event_builder::VERSION;

use crate::langfuse::tracer::turn_fallback::GenerationFallbackStatus;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::types::TraceBody;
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
    /// 对话轮次开始：创建 Trace 根 span 并推迟 agent-run Observation。
    /// Session 分组由观测的 session_id 属性承载。
    pub fn on_turn_start(&mut self, input: &str) {
        // 先登记 sid → 本 turn trace（不受采样影响）：指标出口据此把指标挂到
        // 当前 turn 下；采样 turn 有根 span，指标挂其下，未采样 turn 无根 span，
        // 只共享 trace（parent 为 None）。
        let sampled = self.sampling.should_emit(&self.trace_id, &self.session_id);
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

        // 始终发送 TraceCreate 作为 OTEL 根 span（agent-run 将挂在此 span 下）
        let trace_body = TraceBody {
            id: Some(self.trace_id.clone()),
            user_id: self.user_id.clone(),
            name: Some(format!("turn {}", self.trace_id)),
            session_id: Some(self.session_id.clone()),
            version: Some(VERSION.to_string()),
            metadata: self.trace_metadata(serde_json::Map::new()),
            tags: self.trace_tags(),
            ..Default::default()
        };
        let trace_event = IngestionEvent::TraceCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: crate::langfuse::tracer::event_builder::now_rfc3339(),
            body: trace_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            trace_event,
            &self.trace_id,
            "turn TraceCreate",
        );

        // 推迟 agent-run ObservationCreate 到 on_turn_end，
        // 避免 OTEL span 不可变导致 end_time 无法更新 → 0s latency
        self.agent_start_time = Some(start_time);
        self.agent_input = Some(input.to_string());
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

        let sampled = self.sampling.should_emit(&self.trace_id, &self.session_id);

        // ErrorSpan：错误时始终发送（即使未采样），确保错误可观测
        if is_error && self.config.error_span_always {
            self.emit_error_turn(sampled, failure, &error_class);
        }

        // 未采样的非错误 turn 无事件可发送；未采样 fatal 已补发 synthetic
        // trace/error event，仍须立即 flush，不能依赖定时批处理或进程寿命。
        if !sampled {
            self.sampling.cleanup_turn(&self.trace_id);
            if is_error && self.config.error_span_always {
                let session = Arc::clone(&self.session);
                let trace_id = self.trace_id.clone();
                return tokio::spawn(async move {
                    if let Err(error) = session.flush().await {
                        warn_flush_failure(&trace_id, &error);
                    }
                });
            }
            return tokio::spawn(async {});
        }

        let session = Arc::clone(&self.session);
        let trace_id = self.trace_id.clone();
        let agent_observation_id = self.agent_observation_id.clone();
        let output = if is_error {
            Some(crate::langfuse::tracer::turn_error::failure_output(
                failure.expect("is_error requires failure"),
                &error_class,
            ))
        } else {
            None
        };

        self.sampling.cleanup_turn(&self.trace_id);

        // 取出推迟到现在的 start_time 和 input。
        let agent_start_time = self.agent_start_time.take();
        let agent_input = self.agent_input.take();

        // agent-run ObservationCreate 同步入队（不放进 spawn 任务）：
        // 保证 on_turn_end 返回时全部事件已入队，调用方随后显式 flush() 即可
        // 一次性送达（Batcher::flush 经 mpsc FIFO，先入队者先发送）。
        // 短生命周期进程（-p/print 模式）在 run_session_loop 返回后调用
        // session.flush()，不依赖 spawn 任务的调度时序，避免 trace 随进程退出丢失。
        let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
        let obs_body = ObservationBody {
            id: Some(agent_observation_id.clone()),
            trace_id: Some(trace_id.clone()),
            r#type: ObservationType::Agent,
            name: Some("agent-run".to_string()),
            start_time: agent_start_time,
            end_time: Some(end_time.clone()),
            input: agent_input.map(|s| serde_json::json!(s)),
            output,
            parent_observation_id: Some(trace_id.clone()),
            session_id: Some(self.session_id.clone()),
            version: Some(VERSION.to_string()),
            ..Default::default()
        };
        let obs_event = IngestionEvent::ObservationCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: end_time,
            body: obs_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*session,
            obs_event,
            &trace_id,
            "agent-run ObservationCreate",
        );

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
        self.session.turn_traces().retire_trace(&self.trace_id);
        if !std::thread::panicking() {
            for closed in self.subagent.cleanup_turn_end() {
                self.emit_subagent_close(closed);
            }
        }
    }
}
