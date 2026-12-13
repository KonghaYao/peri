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
        AcpEvent::TurnCommitted { messages, steps } => {
            Some(AcpEventData::TurnCommitted { messages, steps })
        }
        AcpEvent::CompactStarted => Some(AcpEventData::CompactStarted),
        AcpEvent::CompactCompleted {
            summary,
            messages,
            trigger,
            strategy,
            affected_count,
            estimated_tokens_saved,
            files,
            skills,
        } => Some(AcpEventData::CompactCompleted {
            summary,
            messages,
            trigger,
            strategy,
            affected_count,
            estimated_tokens_saved,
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
        AcpEvent::TurnSuspended { .. } => Some(AcpEventData::TurnSuspended),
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
        AcpEvent::CoordinatorMode { active } => Some(AcpEventData::CoordinatorMode { active }),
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
            ("turn_committed", serde_json::json!({"steps": 1})),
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
                Some(AcpEventData::TurnCommitted { messages, .. })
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
    fn test_execution_started_projects_loading_with_actual_request_identity() {
        let decoded = decode_agent_event(AcpEvent::ExecutionStarted {
            generation: "mailbox".into(),
            request_id: "execution".into(),
        });
        assert!(matches!(decoded, Some(AcpEventData::ExecutionStarted {
            request_id,
        }) if request_id == "execution"));
    }

    #[test]
    fn test_coordinator_mode_decodes_to_footer_state() {
        let decoded = decode_agent_event(AcpEvent::CoordinatorMode { active: true });
        assert!(
            matches!(
                decoded,
                Some(AcpEventData::CoordinatorMode { active: true })
            ),
            "CoordinatorMode 必须进入 TUI reducer，驱动 footer 切换"
        );
    }
}
