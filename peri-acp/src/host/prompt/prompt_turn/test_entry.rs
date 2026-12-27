//! 测试入口：保留 `_peri/attempt` 的 response-only 宿主契约。

use std::sync::Arc;

use serde_json::Value;

use crate::host::user_input::UserInputRun;
use crate::host::{AcpServerConfig, SharedSessions};
use crate::session::agent_pool::AgentPool;
use crate::session::executor::ContinuationRequest;
use crate::transport::types::AcpError;
use crate::transport::AcpTransport;

#[allow(clippy::too_many_arguments)] // Test entry preserving the response-only host contract.
pub(crate) async fn run_prompt(
    params: Value,
    sessions: &SharedSessions,
    deployment: &AcpServerConfig,
    transport: &Arc<dyn AcpTransport>,
    pool: Arc<parking_lot::Mutex<AgentPool>>,
    cont_tx: Option<tokio::sync::mpsc::UnboundedSender<ContinuationRequest>>,
    continuation: bool,
    input_ticket: Option<UserInputRun>,
) -> Result<Value, AcpError> {
    super::super::run_prompt_with_outcome(
        params,
        sessions,
        deployment,
        transport,
        pool,
        cont_tx,
        if input_ticket.is_some() {
            crate::host::PromptOrigin::QueuedUser
        } else if continuation {
            crate::host::PromptOrigin::Continuation {
                mq_steering: false,
                pending_result: false,
                recovery: false,
            }
        } else {
            crate::host::PromptOrigin::User
        },
        input_ticket,
        None,
    )
    .await
    .map(|outcome| outcome.response)
}
