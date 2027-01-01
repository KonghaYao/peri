//! Turn 错误的稳定分类与完整诊断观测。

use crate::langfuse::tracer::event_builder::VERSION;
use crate::langfuse::tracer::LangfuseTracer;
use langfuse_client::types::{EventBody, ObservationLevel, TraceBody};
use langfuse_client::{IngestionEvent, ObservationBody, ObservationType};
use peri_acp_types::session::{ExecutionFailure, ExecutionFailureKind};

impl LangfuseTracer {
    pub(super) fn emit_error_turn(
        &self,
        sampled: bool,
        failure: Option<&ExecutionFailure>,
        error_class: &str,
    ) {
        let trace_id = self.trace_id.clone();
        let error_out = failure
            .map(|failure| failure_output(failure, error_class))
            .unwrap_or_else(
                || serde_json::json!({"error_class": error_class, "error_schema_version": 3}),
            );

        if !sampled {
            // 未采样时创建合成 Trace 和最小 agent-run parent，保证 ErrorTurn
            // 不引用不存在的 observation，且 parent 先于 child 入队。
            let trace_body = TraceBody {
                id: Some(trace_id.clone()),
                name: Some(format!("turn {}", trace_id)),
                user_id: self.user_id.clone(),
                input: None,
                output: Some(error_out.clone()),
                session_id: Some(self.session_id.clone()),
                release: None,
                version: Some(VERSION.to_string()),
                public: None,
                metadata: self.trace_metadata(serde_json::Map::from_iter([
                    ("synthetic_error".to_string(), serde_json::json!(true)),
                    ("error_class".to_string(), serde_json::json!(error_class)),
                    ("error_schema_version".to_string(), serde_json::json!(3)),
                ])),
                tags: self.trace_tags(),
                environment: None,
                timestamp: Some(crate::langfuse::tracer::event_builder::now_rfc3339()),
            };
            self.session.turn_traces().register_attributes(&trace_body);
            let trace_event = IngestionEvent::TraceCreate {
                id: crate::langfuse::tracer::event_builder::new_uuid(),
                timestamp: crate::langfuse::tracer::event_builder::now_rfc3339(),
                body: trace_body,
                metadata: None,
            };
            crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
                &*self.session,
                trace_event,
                &trace_id,
                "ErrorTurn synthetic TraceCreate",
            );
            let parent_time = crate::langfuse::tracer::event_builder::now_rfc3339();
            let parent_body = ObservationBody {
                id: Some(self.agent_observation_id.clone()),
                trace_id: Some(trace_id.clone()),
                r#type: ObservationType::Agent,
                name: Some("agent-run-synthetic-error".to_string()),
                start_time: Some(parent_time.clone()),
                end_time: Some(parent_time.clone()),
                output: Some(error_out.clone()),
                parent_observation_id: Some(trace_id.clone()),
                session_id: Some(self.session_id.clone()),
                version: Some(VERSION.to_string()),
                ..Default::default()
            };
            crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
                &*self.session,
                IngestionEvent::ObservationCreate {
                    id: crate::langfuse::tracer::event_builder::new_uuid(),
                    timestamp: parent_time,
                    body: parent_body,
                    metadata: None,
                },
                &trace_id,
                "ErrorTurn synthetic agent-run ObservationCreate",
            );
        }

        // Emit ErrorTurn Event(时点标记,非 span)
        let error_span_id = crate::langfuse::tracer::event_builder::new_uuid();
        let event_body = EventBody {
            id: Some(error_span_id.clone()),
            trace_id: Some(trace_id.clone()),
            name: Some("ErrorTurn".to_string()),
            start_time: Some(crate::langfuse::tracer::event_builder::now_rfc3339()),
            input: None,
            output: Some(error_out),
            metadata: Some(serde_json::json!({
                "is_synthetic": !sampled,
                "was_sampled": sampled,
                "attempt_id": self.attempt_id.as_str(),
                "error_class": error_class,
                "error_schema_version": 3,
            })),
            level: Some(ObservationLevel::Error),
            status_message: None,
            version: Some(VERSION.to_string()),
            environment: None,
            parent_observation_id: Some(self.agent_observation_id.clone()),
        };
        let event_event = IngestionEvent::EventCreate {
            id: crate::langfuse::tracer::event_builder::new_uuid(),
            timestamp: crate::langfuse::tracer::event_builder::now_rfc3339(),
            body: event_body,
            metadata: None,
        };
        crate::langfuse::tracer::event_builder::try_add_or_warn_via_session(
            &*self.session,
            event_event,
            &self.trace_id,
            "ErrorTurn EventCreate",
        );
    }
}

pub(super) fn failure_error_class(failure: &ExecutionFailure) -> String {
    match (failure.kind, failure.http_status) {
        (ExecutionFailureKind::LlmHttp, Some(429)) => "rate_limit".to_string(),
        (ExecutionFailureKind::Internal, _) => "internal".to_string(),
        (ExecutionFailureKind::Llm, _) => "llm_failure".to_string(),
        (ExecutionFailureKind::LlmHttp, _) => "llm_http".to_string(),
    }
}

pub(super) fn failure_output(failure: &ExecutionFailure, error_class: &str) -> serde_json::Value {
    serde_json::json!({
        "error_class": error_class,
        "error_kind": failure.kind.wire_name(),
        "http_status": failure.http_status,
        "message": failure.public_message,
        "diagnostic": failure.diagnostic,
        "error_category": failure.error_category,
        "causes": failure.causes,
        "error_schema_version": 3,
    })
}

#[cfg(test)]
mod tests {
    use crate::langfuse::tracer::turn_error::failure_output;
    use peri_acp_types::session::ExecutionFailure;
    use peri_acp_types::session::ExecutionFailureKind;

    #[test]
    fn error_output_preserves_non_model_causes() {
        let failure = ExecutionFailure {
            kind: ExecutionFailureKind::Internal,
            public_message: "storage token=fixture failed".into(),
            http_status: None,
            diagnostic: None,
            error_category: Some("storage".into()),
            causes: vec!["connection reset\nSQL api_key=fixture".into()],
        };
        let output = failure_output(&failure, "internal");
        assert_eq!(output["message"], failure.public_message);
        assert_eq!(output["error_category"], "storage");
        assert_eq!(output["causes"], serde_json::json!(failure.causes));
        assert_eq!(output["error_schema_version"], 3);
    }
}
