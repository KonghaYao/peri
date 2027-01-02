//! Turn 结束时按 parent 先于 child 的顺序收束遗留 stage 与 generation。

use crate::langfuse::tracer::event_builder::VERSION;

use crate::langfuse::tracer::stages::StageHandle;

use crate::langfuse::tracer::usage;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::types::ObservationLevel;
use langfuse_client::{GenerationBody, IngestionEvent};
use peri_acp_types::command::PromptStopReason;
use peri_acp_types::session::{AttemptTelemetryOutcome, ExecutionFailure};
use peri_agent::agent::events::StageStatus;

pub(super) struct GenerationFallbackStatus<'generation> {
    pub(super) error_class: String,
    pub(super) level: ObservationLevel,
    pub(super) failure: Option<&'generation ExecutionFailure>,
}

impl<'generation> GenerationFallbackStatus<'generation> {
    pub(super) fn for_outcome(outcome: &'generation AttemptTelemetryOutcome) -> Self {
        match outcome {
            AttemptTelemetryOutcome::Failed { failure } => GenerationFallbackStatus {
                error_class: crate::langfuse::tracer::turn_error::failure_error_class(failure),
                level: ObservationLevel::Error,
                failure: Some(failure.as_ref()),
            },
            AttemptTelemetryOutcome::Stopped {
                reason: PromptStopReason::Cancelled,
            } => GenerationFallbackStatus {
                error_class: "cancelled".to_string(),
                level: ObservationLevel::Warning,
                failure: None,
            },
            AttemptTelemetryOutcome::Stopped {
                reason: PromptStopReason::MaxTokens,
            } => GenerationFallbackStatus {
                error_class: "max_tokens".to_string(),
                level: ObservationLevel::Warning,
                failure: None,
            },
            AttemptTelemetryOutcome::Stopped {
                reason: PromptStopReason::MaxTurnRequests,
            } => GenerationFallbackStatus {
                error_class: "max_iterations".to_string(),
                level: ObservationLevel::Warning,
                failure: None,
            },
            AttemptTelemetryOutcome::Stopped {
                reason: PromptStopReason::EndTurn,
            }
            | AttemptTelemetryOutcome::Completed => GenerationFallbackStatus {
                error_class: "lifecycle_incomplete".to_string(),
                level: ObservationLevel::Error,
                failure: None,
            },
        }
    }
}

impl LangfuseTracer {
    pub(super) fn close_stage_parents(&mut self) {
        // 兜底闭合仍活跃/未领取的 stage parent，必须先于 generation/tool child
        // 入队，保证 FIFO ingest 在部分投递时不会留下可避免的孤儿 observation。
        // 跨父 turn 存活的后台分支保留其活跃 stage，等待真实 StageEnded。
        let handles = {
            let subagent = &self.subagent;
            self.stages
                .take_active_except(|agent_id| subagent.runs_past_turn(agent_id))
        };
        for handle in handles {
            self.emit_stage_span_close(&handle, StageStatus::Done, None);
        }
        let stale_replayed: Vec<StageHandle> = {
            let subagent = &self.subagent;
            let remove: Vec<String> = self
                .replayed_stage_handles
                .keys()
                .filter(|agent_id| !subagent.runs_past_turn(agent_id))
                .cloned()
                .collect();
            remove
                .into_iter()
                .filter_map(|agent_id| self.replayed_stage_handles.remove(&agent_id))
                .collect()
        };
        for handle in stale_replayed {
            self.emit_stage_span_close(&handle, StageStatus::Done, None);
        }
    }

    pub(super) fn close_abandoned_generations(
        &mut self,
        fallback_status: &GenerationFallbackStatus<'_>,
        error_class: &str,
    ) {
        let failure = fallback_status.failure;
        let abandoned_generations = {
            let subagent = &self.subagent;
            self.generation
                .take_active_except(|agent_id| subagent.runs_past_turn(agent_id))
        };
        for abandoned in abandoned_generations {
            let (parent_id, ownership_unresolved) = match self.llm_parent(&abandoned.agent_id) {
                Some(parent_id) => (parent_id, false),
                None => (self.agent_observation_id.clone(), true),
            };
            let terminal = abandoned.terminal.as_ref();
            let lifecycle_incomplete = terminal.is_none();
            let input = abandoned.input;
            let first_reasoning_ms = abandoned.completion_start_time.as_deref().and_then(|at| {
                crate::langfuse::tracer::llm_events::elapsed_ms(&abandoned.start_time, at)
            });
            let mut metadata = abandoned
                .retry_metadata
                .unwrap_or_else(|| serde_json::json!({}));
            if input.is_rejected() {
                // 输入冻结被拒：只留标记，不用旧 fallback 冒充实际请求（契约 §3.6）
                crate::langfuse::tracer::input_snapshot::mark_rejected_input(&mut metadata);
            }
            if let Some(object) = metadata.as_object_mut() {
                object.insert(
                    "incomplete".to_string(),
                    serde_json::json!(lifecycle_incomplete),
                );
                object.insert(
                    "terminal_source".to_string(),
                    serde_json::json!(if lifecycle_incomplete {
                        "turn_end_fallback"
                    } else {
                        "llm_end_pending_ownership"
                    }),
                );
                object.insert(
                    "error_class".to_string(),
                    serde_json::json!(if lifecycle_incomplete {
                        error_class
                    } else {
                        "ownership_unresolved"
                    }),
                );
                object.insert(
                    "ownership_unresolved".to_string(),
                    serde_json::json!(ownership_unresolved),
                );
                // 兜底路径与正常结束保持同一 completion 语义：只有 reasoning 能证明起点，
                // 可见文本无事件可测，显式 null。
                object.insert(
                    "completion_start_source".to_string(),
                    serde_json::json!(if first_reasoning_ms.is_some() {
                        "reasoning_chunk"
                    } else {
                        "unavailable"
                    }),
                );
                if let Some(ms) = first_reasoning_ms {
                    object.insert("first_reasoning_ms".to_string(), serde_json::json!(ms));
                }
                object.insert("first_visible_text_ms".to_string(), serde_json::Value::Null);
                if ownership_unresolved {
                    object.insert(
                        "original_agent_id".to_string(),
                        serde_json::json!(&abandoned.agent_id),
                    );
                }
                if let Some(terminal) = terminal {
                    object.insert("model".to_string(), serde_json::json!(&terminal.model));
                    if terminal
                        .usage
                        .as_ref()
                        .is_some_and(|u| !usage::valid_cache_counts(u))
                    {
                        object.insert("inconsistent_cache_counts".into(), serde_json::json!(true));
                    }
                    if let Some(request_id) = &terminal.request_id {
                        object.insert("request_id".to_string(), serde_json::json!(request_id));
                    }
                }
                if let Some(status) = failure.and_then(|failure| failure.http_status) {
                    object.insert("http_status".to_string(), serde_json::json!(status));
                }
            }
            let (output, level, status_message, model, usage_details) =
                if let Some(terminal) = terminal {
                    (
                        Some(safe_generation_output(&terminal.output)),
                        None,
                        Some("ownership_unresolved".to_string()),
                        Some(terminal.model.clone()),
                        terminal.usage.as_ref().map(usage::build_usage_details),
                    )
                } else {
                    (
                        Some(
                            failure
                                .map(|failure| {
                                    crate::langfuse::tracer::turn_error::failure_output(
                                        failure,
                                        error_class,
                                    )
                                })
                                .unwrap_or_else(|| serde_json::json!({"error_class": error_class})),
                        ),
                        Some(fallback_status.level.clone()),
                        Some(error_class.to_string()),
                        None,
                        None,
                    )
                };
            let end_time = crate::langfuse::tracer::event_builder::now_rfc3339();
            let body = GenerationBody {
                id: Some(abandoned.gen_id),
                trace_id: Some(self.trace_id.clone()),
                name: Some(format!("step-{}", abandoned.step)),
                start_time: Some(abandoned.start_time),
                end_time: Some(end_time.clone()),
                completion_start_time: abandoned.completion_start_time,
                input: None,
                output,
                metadata: Some(metadata),
                level,
                status_message,
                model,
                usage_details,
                parent_observation_id: Some(parent_id),
                version: Some(VERSION.to_string()),
                session_id: Some(self.session_id.clone()),
                ..Default::default()
            };
            // 冻结被拒（`Rejected`）时事件不带来源，是直接事件，与 live 结束路径同一分派：
            // 携带来源才用 `try_add_prepared`，否则走同一准入的直接入口。
            let event = IngestionEvent::GenerationCreate {
                id: crate::langfuse::tracer::event_builder::new_uuid(),
                timestamp: end_time,
                body,
                metadata: None,
            };
            match input.into_source() {
                Some(source) => {
                    crate::langfuse::tracer::event_builder::try_add_prepared_or_warn_via_session(
                        &*self.session,
                        event,
                        Some(source),
                        None,
                        &self.trace_id,
                        "incomplete LLM GenerationCreate",
                    )
                }
                None => crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
                    &*self.session,
                    event,
                    &self.trace_id,
                    "incomplete LLM GenerationCreate",
                ),
            }
        }
    }
}

fn safe_generation_output(output: &str) -> serde_json::Value {
    if output.starts_with("ERROR: ") {
        serde_json::json!({"error_class": "provider_or_stream_failure", "text": output})
    } else if let Ok(value) = serde_json::from_str::<serde_json::Value>(output) {
        if value.is_object() {
            value
        } else {
            serde_json::json!({"text": output})
        }
    } else {
        serde_json::json!({"text": output})
    }
}
