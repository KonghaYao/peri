//! ACP Prompt execution — builds and executes the agent via crate::executor.
//! Extracted from original acp_server.rs (2026-05-20 split).

use std::sync::Arc;

use crate::broker::AcpTransportBroker;
use crate::session::event_sink::TransportEventSink;
use crate::session::executor;
use crate::transport::types::AcpError;
use agent_client_protocol_schema::v2::{Meta, StopReason};

use peri_acp_types::interaction::{
    ApprovalDecision, ApprovalItem, InteractionContext, InteractionResponse,
    TrustedInteractionOwner, UserInteractionBroker,
};
use peri_acp_types::permission::{PermissionMode, SharedPermissionMode};
use peri_acp_types::session::{ExecutionFailure, ExecutionFailureKind};
use peri_acp_types::thread::{ThreadId, WorkState};
use serde_json::Value;
use tracing::info;

use peri_agent::session::exec::executor_helpers::CommandLookupFn;

/// Final outcome of the in-process `_peri/attempt` operation. Standard ACP prompts
/// acknowledge insertion and report completion separately through state updates.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct AttemptResult {
    #[serde(flatten)]
    pub stop_reason: StopReason,
    #[serde(rename = "_meta", default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<Meta>,
}

impl AttemptResult {
    fn new(reason: executor::PromptStopReason, pending_tasks: u32) -> Self {
        let stop_reason = match reason {
            executor::PromptStopReason::Cancelled => StopReason::Cancelled,
            executor::PromptStopReason::MaxTurnRequests => StopReason::MaxTurnRequests,
            executor::PromptStopReason::MaxTokens => StopReason::MaxTokens,
            executor::PromptStopReason::EndTurn => StopReason::EndTurn,
        };
        let meta = (pending_tasks > 0).then(|| {
            Meta::from_iter([(
                "peri".to_owned(),
                serde_json::json!({"pendingTasks":pending_tasks}),
            )])
        });
        Self { stop_reason, meta }
    }
}

mod effective_context;
mod model_factories;
use model_factories as models;
mod prompt_outcome;
use prompt_outcome as outcome;
mod stage;
mod telemetry;
pub(super) use outcome::run_prompt_with_outcome;

use super::SharedSessions;

pub use prompt_turn::ACP_TURN_EXECUTION_FAILED_CODE;

#[cfg(test)]
pub(crate) use prompt_turn::execution_failure_to_acp_error;

pub(crate) use prompt_turn::build_transport_broker;

pub(crate) use prompt_turn::approve_scheduled_trigger;

#[cfg(test)]
pub(crate) use prompt_turn::run_prompt;

pub(super) use effective_context::defer_long_context;
#[cfg(test)]
pub(super) use effective_context::ensure_resident_context;

#[cfg(test)]
pub(super) async fn finish_prompt_turn(
    sessions: &SharedSessions,
    session_id: &str,
    continuation: bool,
    result: executor::PromptResult,
    resources: Option<Arc<dyn peri_acp_types::session_resources::SessionResources>>,
) -> Result<Value, AcpError> {
    // 直接构造 PromptResult 的收尾夹具没有在途用户输入。
    prompt_turn::finish_prompt_turn(
        sessions,
        session_id,
        continuation,
        false,
        Default::default(),
        result,
        resources,
    )
    .await
}

#[cfg(test)]
#[path = "prompt_test.rs"]
mod tests;

pub(super) mod frozen_refresh;
#[path = "prompt/prompt_turn.rs"]
mod prompt_turn;
