//! Agent-event DTO conversion; no atom publication.

use crate::kit::acp_types::{AcpEventData, FeedbackChannel, FeedbackLevel, TuiCommandFeedback};
use peri_acp::event::AcpEvent;

use tracing::debug;

/// 将 `peri/agent_event` 通道的 `AcpEvent` DTO 转换为 kit 层的 `AcpEventData`。
///
/// 提交、压缩和回退事件将消息数组直接移交给 UI。未投影的变体返回 `None`。
pub(super) fn decode_agent_event(event: AcpEvent) -> Option<AcpEventData> {
    match event {
        AcpEvent::ExecutionStarted { request_id, .. } => {
            Some(AcpEventData::ExecutionStarted { request_id })
        }
        AcpEvent::UserInputRunStarted { request_id, .. } => Some(AcpEventData::PromptSubmitted {
            request_id: Some(request_id),
        }),
        AcpEvent::UserInputQueueChanged { snapshot } => {
            Some(AcpEventData::UserInputQueueChanged { snapshot })
        }
        AcpEvent::UserInputDelivered {
            generation,
            input_id,
            content,
        } => Some(AcpEventData::UserInputDelivered {
            generation,
            input_id,
            content,
        }),
        AcpEvent::SubagentStarted {
            agent_name,
            instance_id,
            is_background,
            parent_tool_call_id,
        } => Some(AcpEventData::SubagentStarted {
            agent_id: instance_id,
            agent_name,
            is_background,
            parent_tool_call_id,
        }),
        AcpEvent::SubagentStopped {
            instance_id,
            result,
            is_error,
            ..
        } => Some(AcpEventData::SubagentStopped {
            agent_id: instance_id,
            result,
            is_error,
        }),
        // ── §4.8 Agent Event Extensions (P1-5) ──
        AcpEvent::StepCommitted { messages, steps } => {
            Some(AcpEventData::StepCommitted { messages, steps })
        }
        AcpEvent::CompactScheduled { strategy } => {
            Some(AcpEventData::CompactScheduled { strategy })
        }
        AcpEvent::CompactStarted => Some(AcpEventData::CompactStarted),
        AcpEvent::CompactEnded { strategy, outcome } => {
            Some(AcpEventData::CompactEnded { strategy, outcome })
        }
        AcpEvent::CompactCompleted {
            summary,
            messages,
            trigger,
            strategy,
            affected_count,
            estimated_tokens_saved,
            estimated_tokens_after,
            files,
            skills,
        } => Some(AcpEventData::CompactCompleted {
            summary,
            messages,
            trigger,
            strategy,
            affected_count,
            estimated_tokens_saved,
            estimated_tokens_after,
            files,
            skills,
        }),
        AcpEvent::BackgroundTaskCompleted {
            task_id,
            agent_name,
            success,
            output,
            tool_calls_count,
            duration_ms,
            child_thread_id,
        } => Some(AcpEventData::BackgroundTaskCompleted {
            task_id,
            agent_name,
            success,
            output,
            tool_calls_count,
            duration_ms,
            child_thread_id,
        }),
        AcpEvent::LlmRetrying {
            attempt,
            max_attempts,
            delay_ms,
            error,
            ..
        } => Some(AcpEventData::LlmRetrying {
            attempt,
            max_attempts,
            delay_ms,
            error,
        }),
        AcpEvent::AgentExecutionFailed { message } => {
            Some(AcpEventData::AgentExecutionFailed { message })
        }
        AcpEvent::WorkflowProgress {
            run_id,
            workflow_name,
            event_type,
            agent_id,
            phase,
            label,
            agent_status,
            token_count,
            tool_count,
            run_status,
            message,
        } => Some(AcpEventData::WorkflowProgress {
            run_id,
            workflow_name,
            event_type,
            agent_id,
            phase,
            label,
            agent_status,
            token_count,
            tool_count,
            run_status,
            message,
        }),
        AcpEvent::RewindCompleted { messages, .. } => {
            Some(AcpEventData::RewindCompleted { messages })
        }
        // SystemNotification：MCP 上下线等连接状态变化（peri/agent_event 通道
        // 送达），转换为 AcpEventData::SystemNotification 显示系统通知。
        AcpEvent::SystemNotification { text, level } => {
            Some(AcpEventData::SystemNotification(SystemNotification {
                text,
                level,
            }))
        }
        // CommandFeedback：命令执行反馈（Phase 3 事件链路，经 peri/agent_event
        // 通道送达，无标准 SessionUpdate）。level/channel 为 wire string 化
        // camelCase（"info" / "uiOnly"），解析为结构化枚举后推入 dual-bridge。
        // 未知 level 回落 Info、未知 channel 回落 UiOnly（Phase 1 缺省语义）。
        AcpEvent::CommandFeedback {
            level,
            message,
            channel,
        } => Some(AcpEventData::CommandFeedback(TuiCommandFeedback {
            level: match level.as_str() {
                "warning" => FeedbackLevel::Warning,
                "error" => FeedbackLevel::Error,
                _ => FeedbackLevel::Info,
            },
            message,
            channel: match channel.as_str() {
                "session" => FeedbackChannel::Session,
                _ => FeedbackChannel::UiOnly,
            },
        })),
        // TurnSuspended：bg agent/cron/workflow 挂起信号——归档 current_turn、
        // 停止 loading spinner。双轨下线后（2026-08-05-3.0-m-event-chain-canonical）
        // 此信号仅经 ACP peri/agent_event 通道送达。
        AcpEvent::AttemptSuspended { .. } => Some(AcpEventData::TurnSuspended),
        // OAuth 授权事件（host 级，跨 session）：OauthNeeded 打开 popup 收集
        // 授权码，Completed/Failed 关闭 popup 并提示结果。
        AcpEvent::OauthNeeded {
            server_name,
            auth_url,
        } => Some(AcpEventData::OauthNeeded(OauthNeeded {
            server_name,
            auth_url,
        })),
        AcpEvent::OauthCompleted { server_name } => {
            Some(AcpEventData::OauthCompleted { server_name })
        }
        AcpEvent::OauthFailed { server_name, error } => {
            Some(AcpEventData::OauthFailed { server_name, error })
        }
        AcpEvent::OauthRestored { server_name } => {
            Some(AcpEventData::OauthRestored { server_name })
        }
        AcpEvent::GoalSnapshot {
            objective,
            status,
            token_budget,
            tokens_used,
            time_used_seconds,
            continuation_count,
            blocked_reason,
        } => Some(AcpEventData::GoalSnapshot {
            objective,
            status,
            token_budget,
            tokens_used,
            time_used_seconds,
            continuation_count,
            blocked_reason,
        }),
        _ => {
            debug!("kit ACP notifier: AcpEvent variant not yet mapped to AcpEventData, dropping");
            None
        }
    }
}

use peri_acp_types::event_data::OauthNeeded;

use peri_acp_types::event_data::SystemNotification;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_events_preserve_structured_messages() {
        let expected = vec![serde_json::json!({
            "id": "m1",
            "role": "assistant",
            "content": [{"type": "text", "text": "a \"quoted\" reply"}]
        })];
        for (kind, mut value) in [
            ("step_committed", serde_json::json!({"steps": 1})),
            (
                "rewind_completed",
                serde_json::json!({"summary": "rewound"}),
            ),
            (
                "compact_completed",
                serde_json::json!({
                    "summary": "compacted", "trigger": "manual", "strategy": "full",
                    "affected_count": 2, "estimated_tokens_saved": 10, "files": [], "skills": []
                }),
            ),
        ] {
            value["messages"] = serde_json::json!(expected);
            let mut payload = serde_json::json!({"type": kind, "value": value});
            let event = serde_json::from_value(payload.clone()).expect("structured event");
            match decode_agent_event(event) {
                Some(AcpEventData::StepCommitted { messages, .. })
                | Some(AcpEventData::RewindCompleted { messages })
                | Some(AcpEventData::CompactCompleted { messages, .. }) => {
                    assert_eq!(messages, expected);
                }
                _ => panic!("missing transcript for {kind}"),
            }
            payload["value"]["messages"] = serde_json::json!("[]");
            assert!(serde_json::from_value::<AcpEvent>(payload).is_err());
        }
    }

    #[test]
    fn compact_completed_wire_preserves_estimated_tokens_after() {
        let event: AcpEvent = serde_json::from_value(serde_json::json!({
            "type": "compact_completed",
            "value": {
                "summary": "compacted",
                "messages": [],
                "trigger": "auto",
                "strategy": "async",
                "affected_count": 97,
                "estimated_tokens_saved": 121933,
                "estimated_tokens_after": 72780,
                "files": [],
                "skills": []
            }
        }))
        .expect("compact_completed wire event");
        match decode_agent_event(event) {
            Some(AcpEventData::CompactCompleted {
                estimated_tokens_saved,
                estimated_tokens_after,
                ..
            }) => {
                assert_eq!(estimated_tokens_saved, 121_933);
                assert_eq!(estimated_tokens_after, 72_780);
            }
            _ => panic!("missing CompactCompleted mapping"),
        }

        // 旧服务端事件缺省 estimated_tokens_after 时按 0 解码。
        let legacy: AcpEvent = serde_json::from_value(serde_json::json!({
            "type": "compact_completed",
            "value": {
                "summary": "legacy",
                "messages": [],
                "trigger": "manual",
                "strategy": "full",
                "affected_count": 2,
                "estimated_tokens_saved": 0,
                "files": [],
                "skills": []
            }
        }))
        .expect("legacy compact_completed wire event");
        assert!(matches!(
            decode_agent_event(legacy),
            Some(AcpEventData::CompactCompleted {
                estimated_tokens_after: 0,
                ..
            })
        ));
    }

    #[test]
    fn attempt_suspension_preserves_view_and_rejects_removed_wire_types() {
        let attempt = peri_acp_types::identity::AttemptId::new();
        let event = serde_json::json!({"type":"attempt_suspended","value":{"attempt_id":attempt,"agent_id":"agent"}});
        let decoded: AcpEvent = serde_json::from_value(event).unwrap();
        assert!(
            matches!(&decoded, AcpEvent::AttemptSuspended { attempt_id, .. } if attempt_id == attempt.as_str())
        );
        assert!(matches!(
            decode_agent_event(decoded),
            Some(AcpEventData::TurnSuspended)
        ));
        for removed in [["turn", "suspended"], ["turn", "committed"]] {
            let payload = serde_json::json!({"type":removed.join("_"),"value":{"attempt_id":attempt,"agent_id":"agent","steps":1,"messages":[]}});
            assert!(serde_json::from_value::<AcpEvent>(payload).is_err());
        }
        assert!(matches!(
            AcpEventData::decode(&["turn", "suspended"].join("-"), serde_json::Value::Null),
            AcpEventData::Unknown { .. }
        ));
    }

    #[test]
    fn compact_lifecycle_events_decode_to_kit_events() {
        let scheduled = decode_agent_event(AcpEvent::CompactScheduled {
            strategy: "async".into(),
        });
        assert!(matches!(
            scheduled,
            Some(AcpEventData::CompactScheduled { strategy }) if strategy == "async"
        ));
        let ended = decode_agent_event(AcpEvent::CompactEnded {
            strategy: "async".into(),
            outcome: "interrupted".into(),
        });
        assert!(matches!(
            ended,
            Some(AcpEventData::CompactEnded { strategy, outcome })
                if strategy == "async" && outcome == "interrupted"
        ));
    }

    #[test]
    fn test_execution_started_projects_loading_with_actual_request_identity() {
        let decoded = decode_agent_event(AcpEvent::ExecutionStarted {
            generation: "mailbox".into(),
            request_id: "execution".into(),
        });
        assert!(matches!(decoded, Some(AcpEventData::ExecutionStarted {
            request_id,
        }) if request_id == "execution"));
    }
}
