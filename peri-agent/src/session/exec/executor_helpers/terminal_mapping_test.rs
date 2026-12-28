use peri_acp_types::command::PromptStopReason;
use peri_acp_types::error::AgentError;
use peri_acp_types::event::AttemptErrorKind;
use peri_acp_types::event::AttemptStatus;
use peri_acp_types::session::ExecutionFailureKind;
use peri_acp_types::session::EXECUTION_FAILURE_FALLBACK_MESSAGE;

use crate::agent::stages::LoopResult;

#[test]
fn fatal_llm_error_preserves_original_content() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::LlmError(
            "provider 500: Authorization: Bearer top-secret-key".to_string(),
        )),
        false,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::EndTurn);
    assert_eq!(terminal.turn_status, AttemptStatus::Error);
    assert_eq!(terminal.turn_error_kind, Some(AttemptErrorKind::LlmFailure));
    let failure = terminal.failure.expect("fatal error 必须携带 failure");
    assert_eq!(failure.kind, ExecutionFailureKind::Llm);
    assert!(failure.http_status.is_none());
    assert!(
        !failure.public_message.is_empty(),
        "public message 必须非空"
    );
    assert!(failure.public_message.contains("top-secret-key"));
    assert!(failure.public_message.contains("provider 500"));
    assert!(failure.public_message.contains("Bearer top-secret-key"));
}

#[test]
fn interrupted_maps_to_no_failure() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Interrupted,
        false,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(terminal.turn_status, AttemptStatus::Interrupted);
    assert_eq!(
        terminal.turn_error_kind,
        Some(AttemptErrorKind::Interrupted)
    );
    assert!(
        terminal.failure.is_none(),
        "Interrupted 不得升级为 fatal failure"
    );
}

#[test]
fn legacy_error_interrupted_maps_to_interrupted_terminal() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::Interrupted),
        false,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(terminal.turn_status, AttemptStatus::Interrupted);
    assert_eq!(
        terminal.turn_error_kind,
        Some(AttemptErrorKind::Interrupted)
    );
    assert!(terminal.failure.is_none());
}

#[test]
fn cancelled_error_maps_to_no_failure() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::LlmError("cancelled while failing".to_string())),
        true,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(terminal.turn_status, AttemptStatus::Interrupted);
    assert_eq!(
        terminal.turn_error_kind,
        Some(AttemptErrorKind::Interrupted)
    );
    assert!(
        terminal.failure.is_none(),
        "用户 cancel 不得升级为 fatal failure"
    );
}

#[test]
fn max_iterations_maps_to_no_failure() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::MaxIterationsExceeded(500)),
        false,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::MaxTurnRequests);
    assert_eq!(terminal.turn_status, AttemptStatus::Error);
    assert_eq!(
        terminal.turn_error_kind,
        Some(AttemptErrorKind::MaxIterations)
    );
    assert!(
        terminal.failure.is_none(),
        "MaxIterationsExceeded 不得升级为 fatal failure"
    );
}

#[test]
fn output_truncated_maps_to_max_tokens_without_fatal_failure() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::OutputTruncated { attempts: 3 }),
        false,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::MaxTokens);
    assert_eq!(terminal.turn_status, AttemptStatus::Error);
    assert_eq!(terminal.turn_error_kind, Some(AttemptErrorKind::LlmFailure));
    assert!(terminal.failure.is_none());
    assert_eq!(
        peri_acp_types::session::AttemptTelemetryOutcome::from_result(
            terminal.stop_reason,
            terminal.failure,
        ),
        peri_acp_types::session::AttemptTelemetryOutcome::Stopped {
            reason: PromptStopReason::MaxTokens,
        },
    );
}

#[test]
fn cancelled_output_truncation_maps_to_cancelled() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::OutputTruncated { attempts: 3 }),
        true,
    );
    assert_eq!(terminal.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(terminal.turn_status, AttemptStatus::Interrupted);
    assert!(terminal.failure.is_none());
}

#[test]
fn cancelled_max_iterations_maps_to_interrupted_terminal() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::MaxIterationsExceeded(500)),
        true,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(terminal.turn_status, AttemptStatus::Interrupted);
    assert_eq!(
        terminal.turn_error_kind,
        Some(AttemptErrorKind::Interrupted)
    );
    assert!(terminal.failure.is_none());
}

#[test]
fn completed_maps_to_success_no_failure() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Completed,
        false,
    );
    assert!(terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::EndTurn);
    assert_eq!(terminal.turn_status, AttemptStatus::Done);
    assert_eq!(terminal.turn_error_kind, None);
    assert!(terminal.failure.is_none());
}

#[test]
fn hook_stopped_maps_to_success_no_failure() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::HookStopped {
            unprocessed_tool_calls: vec!["call-1".into()],
        },
        false,
    );
    assert!(terminal.ok, "主会话 HookStop 是正常结束，不是失败");
    assert_eq!(terminal.stop_reason, PromptStopReason::EndTurn);
    assert_eq!(terminal.turn_status, AttemptStatus::Done);
    assert_eq!(terminal.turn_error_kind, None);
    assert!(
        terminal.failure.is_none(),
        "HookStop 不得升级为 fatal failure"
    );
}

#[test]
fn settlement_due_is_defensive_failure_not_panic() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::SettlementDue {
            unprocessed_tool_calls: Vec::new(),
        },
        false,
    );
    assert!(!terminal.ok, "主 executor 不得把 child 收尾结果当成功");
    assert_eq!(terminal.turn_status, AttemptStatus::Error);
    assert_eq!(terminal.turn_error_kind, Some(AttemptErrorKind::Internal));
    assert!(
        terminal.failure.is_some(),
        "混用边界必须显式报告，而不是 panic 或静默完成"
    );
}

#[test]
fn completed_after_late_cancel_remains_committed_success() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Completed,
        true,
    );
    assert!(terminal.ok);
    assert_eq!(terminal.stop_reason, PromptStopReason::EndTurn);
    assert_eq!(terminal.turn_status, AttemptStatus::Done);
    assert_eq!(terminal.turn_error_kind, None);
    assert!(terminal.failure.is_none());
}

#[test]
fn llm_http_error_preserves_original_message() {
    let terminal = crate::session::exec::executor_helpers::v2_execute::classify_loop_terminal(
        &LoopResult::Error(AgentError::LlmHttpError {
            status: 421,
            message: "Misdirected Request token=secret-provider-body".to_string(),
        }),
        false,
    );
    assert!(!terminal.ok);
    assert_eq!(terminal.turn_status, AttemptStatus::Error);
    assert_eq!(terminal.turn_error_kind, Some(AttemptErrorKind::LlmFailure));
    let failure = terminal.failure.expect("fatal error 必须携带 failure");
    assert_eq!(failure.kind, ExecutionFailureKind::LlmHttp);
    assert_eq!(failure.http_status, Some(421));
    assert!(failure.public_message.contains("LLM HTTP 421"));
    assert!(failure.public_message.contains("Misdirected Request"));
    assert!(failure.public_message.contains("secret-provider-body"));
    assert!(!failure.public_message.contains("[redacted]"));
}

#[test]
fn fallback_message_is_non_empty_and_safe() {
    assert!(!EXECUTION_FAILURE_FALLBACK_MESSAGE.is_empty());
    assert!(!EXECUTION_FAILURE_FALLBACK_MESSAGE.contains("secret"));
}
