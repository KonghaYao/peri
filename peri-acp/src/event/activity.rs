//! Compact Peri Agent activity projection with complete failure diagnostics.

use std::collections::BTreeMap;

use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::tasks::BgRegistryEvent;
use serde::{Deserialize, Serialize};

pub const AGENT_ACTIVITY_SCHEMA_VERSION: u32 = peri_acp_types::peri_caps::PERI_EVENT_SCHEMA;
const LABEL_MAX_BYTES: usize = 128;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentActivityKind {
    Subagent,
    BackgroundTask,
    Compact,
    Context,
    LlmRetry,
    Workflow,
    Rewind,
    Attempt,
    Agent,
    System,
    Oauth,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentActivityStatus {
    Running,
    Completed,
    Failed,
    Warning,
    Suspended,
    Cancelled,
    Info,
}

/// Stable compact wire DTO with bounded text and optional failure diagnostics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentActivityWire {
    pub schema_version: u32,
    pub kind: AgentActivityKind,
    pub status: AgentActivityStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_background: Option<bool>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub metrics: BTreeMap<String, u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub attributes: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub details: Option<serde_json::Value>,
}

impl AgentActivityWire {
    fn new(kind: AgentActivityKind, status: AgentActivityStatus) -> Self {
        Self {
            schema_version: AGENT_ACTIVITY_SCHEMA_VERSION,
            kind,
            status,
            correlation_id: None,
            label: None,
            is_background: None,
            metrics: BTreeMap::new(),
            attributes: BTreeMap::new(),
            details: None,
        }
    }

    fn correlated(mut self, namespace: &str, value: &str) -> Self {
        self.correlation_id = Some(format!("{namespace}:{value}"));
        self
    }

    fn labelled(mut self, value: &str) -> Self {
        self.label = safe_label(value);
        self
    }
}

/// Maps only user-relevant lifecycle facts. The exhaustive outer event match is
/// deliberate: a new event cannot silently inherit activity-wire eligibility.
pub fn map_agent_activity(event: &ExecutorEvent) -> Option<AgentActivityWire> {
    use AgentActivityKind as K;
    use AgentActivityStatus as S;

    let mut activity = match event {
        ExecutorEvent::Originated(scoped) => return map_agent_activity(&scoped.event),
        ExecutorEvent::SubagentStarted {
            agent_name,
            instance_id,
            is_background,
            parent_tool_call_id: _,
        } => {
            let mut item = AgentActivityWire::new(K::Subagent, S::Running)
                .correlated("subagent", instance_id)
                .labelled(agent_name);
            item.is_background = Some(*is_background);
            item
        }
        ExecutorEvent::SubagentStopped {
            agent_name,
            is_error,
            instance_id,
            result: _,
            subagent_failure: _,
        } => AgentActivityWire::new(
            K::Subagent,
            if *is_error { S::Failed } else { S::Completed },
        )
        .correlated("subagent", instance_id)
        .labelled(agent_name),
        ExecutorEvent::BackgroundTaskCompleted(result) => {
            let mut item = AgentActivityWire::new(
                K::BackgroundTask,
                if result.success {
                    S::Completed
                } else {
                    S::Failed
                },
            )
            .correlated("background_task", &result.task_id)
            .labelled(&result.agent_name);
            item.is_background = Some(true);
            item.metrics
                .insert("tool_count".into(), result.tool_calls_count as u64);
            item.metrics
                .insert("duration_ms".into(), result.duration_ms);
            if result.timed_out {
                item.attributes.insert("reason".into(), "timed_out".into());
            }
            item
        }
        ExecutorEvent::CompactStarted {
            step,
            strategy,
            trigger,
            ..
        } => {
            let mut item =
                AgentActivityWire::new(K::Compact, S::Running).correlated("compact", "current");
            item.metrics.insert("step".into(), *step as u64);
            item.attributes
                .insert("strategy".into(), wire_name(strategy));
            item.attributes.insert("trigger".into(), wire_name(trigger));
            item
        }
        // Phase 5 Step 4：CompactCompleted 收敛为重建信号三字段
        // （summary/messages/trigger）——activity 观测仅保留 trigger 与消息数。
        ExecutorEvent::CompactCompleted {
            messages, trigger, ..
        } => {
            let mut item =
                AgentActivityWire::new(K::Compact, S::Completed).correlated("compact", "current");
            item.metrics
                .insert("message_count".into(), messages.len() as u64);
            item.attributes.insert("trigger".into(), wire_name(trigger));
            item
        }
        ExecutorEvent::ContextWarning {
            used_tokens,
            total_tokens,
            ..
        } => {
            let mut item =
                AgentActivityWire::new(K::Context, S::Warning).correlated("context", "current");
            item.metrics.insert("used_tokens".into(), *used_tokens);
            item.metrics.insert("total_tokens".into(), *total_tokens);
            item
        }
        ExecutorEvent::LlmRetrying {
            attempt,
            max_attempts,
            delay_ms,
            error: _,
            diagnostic: _,
        } => {
            let mut item = AgentActivityWire::new(K::LlmRetry, S::Warning);
            item.metrics.insert("attempt".into(), *attempt as u64);
            item.metrics
                .insert("max_attempts".into(), *max_attempts as u64);
            item.metrics.insert("delay_ms".into(), *delay_ms);
            item
        }
        ExecutorEvent::WorkflowProgress(progress) => {
            let status = match progress.run_status.as_deref() {
                Some("completed") => S::Completed,
                Some("failed" | "killed") => S::Failed,
                _ => match progress.agent_status.as_deref() {
                    Some("done") => S::Completed,
                    Some("dead") => S::Failed,
                    Some("skipped") => S::Cancelled,
                    _ => S::Running,
                },
            };
            let mut item = AgentActivityWire::new(K::Workflow, status)
                .correlated("workflow", &progress.run_id)
                .labelled(&progress.workflow_name);
            if let Some(value) = progress.token_count {
                item.metrics.insert("token_count".into(), value);
            }
            if let Some(value) = progress.tool_count {
                item.metrics.insert("tool_count".into(), value);
            }
            if let Some(value) = allowlisted(
                progress.event_type.as_str(),
                &[
                    "run_started",
                    "phase_started",
                    "phase_done",
                    "agent_started",
                    "agent_progress",
                    "agent_done",
                    "run_done",
                ],
            ) {
                item.attributes.insert("event_type".into(), value.into());
            }
            item
        }
        ExecutorEvent::RewindCompleted { .. } => AgentActivityWire::new(K::Rewind, S::Completed),
        ExecutorEvent::AttemptSuspended { attempt_id, .. } => {
            AgentActivityWire::new(K::Attempt, S::Suspended).correlated("attempt", attempt_id)
        }
        ExecutorEvent::AgentExecutionFailed { message: _ } => {
            AgentActivityWire::new(K::Agent, S::Failed)
        }
        ExecutorEvent::SystemNotification { level, text: _ } => {
            let status = match level.as_str() {
                "error" => S::Failed,
                "warn" | "warning" => S::Warning,
                _ => S::Info,
            };
            AgentActivityWire::new(K::System, status)
        }
        ExecutorEvent::OauthNeeded {
            server_name,
            auth_url: _,
        } => AgentActivityWire::new(K::Oauth, S::Warning).labelled(server_name),
        ExecutorEvent::OauthCompleted { server_name } => {
            AgentActivityWire::new(K::Oauth, S::Completed).labelled(server_name)
        }
        ExecutorEvent::OauthFailed {
            server_name,
            error: _,
        } => AgentActivityWire::new(K::Oauth, S::Failed).labelled(server_name),
        ExecutorEvent::BudgetThresholdHit {
            threshold,
            tokens_in,
            tokens_out,
            ..
        } => {
            let mut item =
                AgentActivityWire::new(K::Context, S::Warning).correlated("context", "current");
            item.metrics.insert("tokens_in".into(), *tokens_in);
            item.metrics.insert("tokens_out".into(), *tokens_out);
            item.attributes
                .insert("threshold".into(), wire_name(threshold));
            item
        }
        ExecutorEvent::WorkflowStarted {
            workflow_id,
            ..
        } => AgentActivityWire::new(K::Workflow, S::Running).correlated("workflow", workflow_id),
        ExecutorEvent::WorkflowEnded {
            workflow_id,
            agents_spawned,
            tool_calls,
            ..
        } => {
            let mut item = AgentActivityWire::new(K::Workflow, S::Completed)
                .correlated("workflow", workflow_id);
            item.metrics
                .insert("agent_count".into(), *agents_spawned as u64);
            item.metrics.insert("tool_count".into(), *tool_calls as u64);
            item
        }
        ExecutorEvent::BgRegistryEvent(event) => map_bg_registry_activity(event),
        ExecutorEvent::AiReasoning { .. }
        | ExecutorEvent::UserInputQueueChanged(_)
        | ExecutorEvent::UserInputRunStarted { .. }
        | ExecutorEvent::UserInputDelivered { .. }
        | ExecutorEvent::TextChunk { .. }
        | ExecutorEvent::ToolStart { .. }
        | ExecutorEvent::ToolEnd { .. }
        | ExecutorEvent::SystemReminder { .. }
        | ExecutorEvent::StateSnapshot(_)
        | ExecutorEvent::StepCommitted { .. }
        | ExecutorEvent::StateSnapshotMeta { .. }
        | ExecutorEvent::GoalSnapshot { .. }
        | ExecutorEvent::CompactScheduled { .. }
        | ExecutorEvent::CompactEnded { .. }
        | ExecutorEvent::MessageAdded(_)
        | ExecutorEvent::LlmCallStart { .. }
        | ExecutorEvent::LlmRequestPayload { .. }
        | ExecutorEvent::LlmCallEnd { .. }
        | ExecutorEvent::TodoUpdate(_)
        | ExecutorEvent::BgToolStep { .. }
        | ExecutorEvent::SessionStarted { .. }
        | ExecutorEvent::AttemptStarted { .. }
        | ExecutorEvent::AttemptEnded { .. }
        | ExecutorEvent::MiddlewareStarted { .. }
        | ExecutorEvent::MiddlewareEnded { .. }
        // 命令反馈经 peri/agent_event 通道送达 TUI 通知条，不写 agent_activity
        // （该通道禁止消息/错误文本，CommandFeedback.message 是用户可见文本）
        | ExecutorEvent::CommandFeedback(_) => return None,
    };
    activity.details = match event {
        ExecutorEvent::LlmRetrying {
            error, diagnostic, ..
        } => Some(serde_json::json!({
            "message": peri_acp_types::session::bounded_error_message(error, 2_000),
            "diagnostic": diagnostic,
        })),
        ExecutorEvent::AgentExecutionFailed { message } => Some(serde_json::json!({
            "message": peri_acp_types::session::bounded_error_message(message, 2_000),
        })),
        ExecutorEvent::SubagentStopped {
            result,
            subagent_failure,
            is_error: true,
            ..
        } => Some(serde_json::json!({
            "message": peri_acp_types::session::bounded_error_message(result, 2_000),
            "subagent_failure": subagent_failure,
        })),
        ExecutorEvent::BackgroundTaskCompleted(result) if !result.success => {
            Some(serde_json::json!({
                "message": peri_acp_types::session::bounded_error_message(&result.output, 2_000),
                "subagent_failure": result.subagent_failure,
                "child_thread_id": result.child_thread_id,
                "shell_output": result.shell_output,
            }))
        }
        ExecutorEvent::SystemNotification { level, text }
            if matches!(level.as_str(), "error" | "warn" | "warning") =>
        {
            Some(serde_json::json!({
                "message": peri_acp_types::session::bounded_error_message(text, 2_000),
            }))
        }
        _ => None,
    };
    Some(activity)
}

fn map_bg_registry_activity(event: &BgRegistryEvent) -> AgentActivityWire {
    use AgentActivityKind::BackgroundTask;
    use AgentActivityStatus::{Cancelled, Completed, Failed, Running};
    match event {
        BgRegistryEvent::Started { task_id, kind, .. } => {
            let mut item = AgentActivityWire::new(BackgroundTask, Running)
                .correlated("background_task", task_id);
            item.is_background = Some(true);
            item.attributes.insert("task_kind".into(), wire_name(kind));
            item
        }
        BgRegistryEvent::Completed {
            task_id,
            kind,
            success,
            duration_ms,
            ..
        } => {
            let mut item =
                AgentActivityWire::new(BackgroundTask, if *success { Completed } else { Failed })
                    .correlated("background_task", task_id);
            item.is_background = Some(true);
            item.metrics.insert("duration_ms".into(), *duration_ms);
            if let Some(kind) = kind {
                item.attributes.insert("task_kind".into(), wire_name(kind));
            }
            item
        }
        BgRegistryEvent::Cancelled { task_id, reason: _ } => {
            let mut item = AgentActivityWire::new(BackgroundTask, Cancelled)
                .correlated("background_task", task_id);
            item.is_background = Some(true);
            item
        }
        BgRegistryEvent::Updated { task_id, status } => {
            let mut item = AgentActivityWire::new(
                BackgroundTask,
                if status == "running" {
                    Running
                } else {
                    AgentActivityStatus::Warning
                },
            )
            .correlated("background_task", task_id);
            item.is_background = Some(true);
            item
        }
    }
}

fn safe_label(value: &str) -> Option<String> {
    let normalized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() {
        return None;
    }
    Some(truncate_utf8(&normalized, LABEL_MAX_BYTES))
}

fn truncate_utf8(value: &str, max_bytes: usize) -> String {
    if value.len() <= max_bytes {
        return value.to_string();
    }
    let mut end = max_bytes;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

fn wire_name<T: Serialize>(value: &T) -> String {
    serde_json::to_string(value)
        .unwrap_or_else(|_| "unknown".into())
        .trim_matches('"')
        .to_string()
}

fn allowlisted<'a>(value: &'a str, allowed: &[&str]) -> Option<&'a str> {
    allowed.contains(&value).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use peri_acp_types::event::{BackgroundTaskResult, CompactStrategy, CompactTrigger};

    #[test]
    fn subagent_lifecycle_preserves_identity_and_failure_result() {
        let started = map_agent_activity(&ExecutorEvent::SubagentStarted {
            agent_name: " Research\nAgent ".into(),
            instance_id: "private-instance-id".into(),
            is_background: true,
            parent_tool_call_id: None,
        })
        .unwrap();
        let stopped = map_agent_activity(&ExecutorEvent::SubagentStopped {
            agent_name: "Research Agent".into(),
            result: "SECRET_RESULT_SENTINEL".into(),
            is_error: false,
            instance_id: "private-instance-id".into(),
            subagent_failure: None,
        })
        .unwrap();
        assert_eq!(started.correlation_id, stopped.correlation_id);
        assert_eq!(started.label.as_deref(), Some("Research Agent"));
        let wire = serde_json::to_string(&stopped).unwrap();
        assert!(wire.contains("private-instance-id"));
        assert!(!wire.contains("SECRET_RESULT_SENTINEL"));
    }

    #[test]
    fn compact_projection_contains_counts_not_sensitive_bodies() {
        // activity 投影仅暴露 allowlist 计数，不泄漏摘要/路径。
        let event = ExecutorEvent::CompactCompleted {
            summary: "SECRET_SUMMARY".into(),
            messages: vec![],
            trigger: CompactTrigger::Auto,
            strategy: CompactStrategy::Smart,
            affected_count: 3,
            estimated_tokens_saved: 100,
            estimated_tokens_after: 0,
            files: vec![],
            skills: vec![],
        };
        let completed = map_agent_activity(&event).unwrap();
        let started = map_agent_activity(&ExecutorEvent::CompactStarted {
            attempt_id: "raw-turn".into(),
            agent_id: "raw-agent".into(),
            step: 2,
            strategy: CompactStrategy::Smart,
            trigger: CompactTrigger::Auto,
        })
        .unwrap();
        assert_eq!(started.correlation_id, completed.correlation_id);
        let wire = serde_json::to_string(&completed).unwrap();
        for prohibited in ["SECRET_SUMMARY", "messages"] {
            assert!(
                !wire.contains(prohibited),
                "prohibited field leaked: {prohibited}"
            );
        }
    }

    #[test]
    fn background_failure_projection_preserves_output_and_identity() {
        let event = ExecutorEvent::BackgroundTaskCompleted(BackgroundTaskResult {
            task_id: "raw-task-id".into(),
            agent_name: "explorer".into(),
            prompt_summary: "SECRET_PROMPT".into(),
            success: false,
            output: "SECRET_OUTPUT".into(),
            tool_calls_count: 7,
            duration_ms: 900,
            timed_out: true,
            child_thread_id: Some("raw-thread-id".into()),
            subagent_failure: None,
            shell_output: Some(Box::new(peri_acp_types::event::ShellOutput {
                stdout_path: Some("/private/SECRET_STDOUT.log".into()),
                stderr_path: Some("/private/SECRET_STDERR.log".into()),
                complete: false,
                error: Some("SECRET_FILE_ERROR".into()),
                exit_code: Some(1),
            })),
        });
        let wire = serde_json::to_string(&map_agent_activity(&event).unwrap()).unwrap();
        assert!(wire.contains("\"tool_count\":7"));
        assert!(wire.contains("timed_out"));
        assert!(!wire.contains("SECRET_PROMPT"));
        for detail in [
            "raw-task-id",
            "SECRET_OUTPUT",
            "raw-thread-id",
            "SECRET_STDOUT",
            "SECRET_STDERR",
            "SECRET_FILE_ERROR",
        ] {
            assert!(wire.contains(detail));
        }
    }
}
