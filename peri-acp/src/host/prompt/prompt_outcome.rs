//! Host-only completion facts. ACP response content remains unchanged.

use std::sync::Arc;

use peri_agent::session::subagent::ChildRunReplies;
use serde_json::Value;

use crate::host;
use crate::session::executor;
use crate::transport::types::AcpError;

pub(in crate::host) struct PromptOutcome {
    pub response: Value,
    /// Withdraw the admitted work intent when no executor received this turn.
    pub unstarted: bool,
    pub execution_binding: Option<peri_acp_types::session::ExecutionBinding>,
    /// Only the successful recovered child's own reply. Never serialized into an ACP response.
    pub child_output: Option<String>,
}

impl PromptOutcome {
    pub(super) fn unstarted(response: Value) -> Self {
        Self {
            response,
            unstarted: true,
            execution_binding: None,
            child_output: None,
        }
    }
}

/// Read the executor's committed active snapshot before the host adopts it. A failed
/// attempt can still contain partial text, and an unstarted one can report EndTurn.
pub(super) fn recovered_child_output(
    replies: Option<ChildRunReplies>,
    result: &executor::PromptResult,
) -> Option<String> {
    let replies = replies?;
    if !result.ok
        || result.failure.is_some()
        || result.persistence_inconsistent
        || result.execution_binding.is_none()
        || result.stop_reason != executor::PromptStopReason::EndTurn
    {
        return None;
    }
    let text = replies.latest_active_text(&result.persisted_payloads);
    (!text.is_empty()).then_some(text)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::host) async fn run_prompt_with_outcome(
    mut params: Value,
    sessions: &host::SharedSessions,
    deployment: &host::AcpServerConfig,
    transport: &Arc<dyn crate::transport::AcpTransport>,
    pool: Arc<parking_lot::Mutex<crate::session::agent_pool::AgentPool>>,
    cont_tx: Option<tokio::sync::mpsc::UnboundedSender<executor::ContinuationRequest>>,
    origin: host::PromptOrigin,
    input_ticket: Option<host::user_input::UserInputRun>,
    completion: Option<crate::session::event_sink::AttemptCompletion>,
) -> Result<PromptOutcome, AcpError> {
    // 标准 session/prompt 的派发沿用邮箱准入，但不能向线缆报告为 session/input/*。
    let wire_origin = match &input_ticket {
        Some(run) if run.ticket.is_direct_prompt() => host::PromptOrigin::User,
        _ => origin,
    };
    let notifications =
        host::execution::ExecutionNotifications::from_params(&mut params, wire_origin)?;
    let session_id = host::extract_session_id(&params, "").to_owned();
    let attempt_activation = match deployment.session_manager.get_session(&session_id) {
        Some(runtime) => {
            let activation = Arc::clone(&runtime.activation);
            let queue = runtime.v2_message_queue.clone();
            let result_watermark = runtime.async_result_mailbox.admission_watermark();
            drop(runtime);
            let watermark = queue.admission_watermark().await.unwrap_or(None);
            Some((activation, watermark, result_watermark))
        }
        None => None,
    };
    let result = crate::host::prompt::prompt_turn::run_prompt_attempt(
        params,
        sessions,
        deployment,
        transport,
        pool,
        cont_tx,
        !matches!(origin, host::PromptOrigin::User),
        input_ticket.clone(),
        completion.clone(),
        &notifications,
        attempt_activation.as_ref(),
    )
    .await;
    if result.is_err() {
        if let Some((activation, watermark, result_watermark)) = &attempt_activation {
            activation.record_failed_attempt(watermark.clone());
            activation.record_failed_result_watermark(*result_watermark);
        }
        if notifications
            .finish_early(
                &session_id,
                "error",
                sessions,
                deployment,
                transport,
                completion,
            )
            .await
        {
            if let Some(run) = &input_ticket {
                run.mark_terminal_delivered();
            }
        }
    }
    result
}

#[cfg(test)]
#[path = "prompt_outcome_test.rs"]
mod tests;
