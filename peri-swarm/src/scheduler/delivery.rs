//! Delivery of one claimed invocation to its target (`plan §5.2`/`§5.3`).
//!
//! Classification reads [`SwarmError::kind`]/[`SwarmError::code`] and, only for
//! the target-agent application matrix, the diagnostic path in `details`. It
//! never reads the message. A missing or dead `existing_session` target is a
//! permanent `target_session_failed` and pauses the automation; a transient
//! `503`/`429`/`5xx` keeps the invocation queued; a `409`/`422` is terminal for
//! this invocation but never pauses the automation.
//!
//! A `new_session` target with a saved agent is delivered as the same typed
//! [`SavedAgentSelection`] an interactive create uses. The scheduler holds no
//! Agents port: the session create owner performs the single registry read, the
//! applicability check and the snapshot freeze.
//!
//! [`DeliveryTargets`] is the narrow adapter over the public [`SwarmService`]
//! boundary: create/retrieve/accept-input only. It adds no service method and
//! no storage, holds no execution handle (P3 S1), and lets the scheduler tests
//! inject the failure classification without a second service implementation.

use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;

use crate::domain::input_id::input_id_for_key;
use crate::domain::{
    resolve_cwd, AutomationEnvironment, AutomationInputMessage, AutomationRow, AutomationTarget,
    EnvironmentKind, ErrorCode, ErrorKind, InputKind, InputMode, InputSubmission, InvocationError,
    InvocationRow, LogicalId, SavedAgentSelection, SessionState, SkipReason, SwarmError,
    UpdateField,
};
use crate::service::{CreateSessionCommand, CreateSessionResult, SwarmService};
use crate::vaults::session::VaultIds;

/// Outcome of one delivery attempt, before the terminal/retry decision.
#[derive(Debug)]
pub(crate) enum DeliveryResult {
    /// The target accepted the message (not the agent's work finished).
    Completed { session_id: String },
    /// A turn was already running; the official `pending_delivery` skip.
    Skipped { reason: SkipReason },
    /// Permanent failure for this occurrence.
    Failed {
        error: InvocationError,
        /// Only a missing/dead existing-session target pauses the automation.
        pause: bool,
    },
    /// The deployment was unavailable (`503`/`429`/`502`); retry under a lease.
    Retry { error: InvocationError },
}

/// The public service operations delivery needs.
///
/// `create_session`/`accept_turn` return once the target committed the message
/// and handed the turn to its executor: the invocation is `completed` at that
/// point, and the scheduler never holds an execution handle.
#[async_trait]
pub(crate) trait DeliveryTargets: Send + Sync {
    async fn create_session(&self, command: CreateSessionCommand) -> Result<String, SwarmError>;
    async fn session_state(&self, logical_id: &LogicalId) -> Result<SessionState, SwarmError>;
    async fn accept_turn(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<(), SwarmError>;
}

#[async_trait]
impl DeliveryTargets for Arc<dyn SwarmService> {
    async fn create_session(&self, command: CreateSessionCommand) -> Result<String, SwarmError> {
        let result: CreateSessionResult = self.as_ref().create_session(command).await?;
        Ok(result.session.id.clone())
    }

    async fn session_state(&self, logical_id: &LogicalId) -> Result<SessionState, SwarmError> {
        Ok(self.as_ref().get_session(logical_id).await?.state)
    }

    async fn accept_turn(
        &self,
        logical_id: &LogicalId,
        submission: InputSubmission,
    ) -> Result<(), SwarmError> {
        self.as_ref().accept_input(logical_id, submission).await?;
        Ok(())
    }
}

/// Deliver `invocation` to the target saved on `automation`.
pub(crate) async fn deliver_invocation(
    targets: &dyn DeliveryTargets,
    workspace_root: &Path,
    automation: &AutomationRow,
    invocation: &InvocationRow,
) -> DeliveryResult {
    match &automation.target {
        AutomationTarget::NewSession { .. } => {
            deliver_new_session(targets, workspace_root, automation, invocation).await
        }
        AutomationTarget::ExistingSession { .. } => {
            deliver_existing_session(targets, automation, invocation).await
        }
    }
}

/// The agent half of a `new_session` delivery.
///
/// A saved target forwards the same typed selector an interactive create uses:
/// the create owner reads the registry once, checks applicability with the
/// `target.agent` prefix and freezes the snapshot. The scheduler therefore
/// never holds an Agents port and cannot drift a second applicability table. An
/// inline target keeps its historical `root` session.
struct NewSessionAgent {
    model: Option<String>,
    instructions: Option<String>,
    mcp_tools: Vec<crate::domain::McpToolSpec>,
    saved_agent: Option<SavedAgentSelection>,
}

fn new_session_agent(
    agent: Option<&crate::domain::AutomationAgentConfig>,
    agent_id: Option<&str>,
) -> Result<NewSessionAgent, SwarmError> {
    if let Some(agent_id) = agent_id {
        return Ok(NewSessionAgent {
            model: None,
            instructions: None,
            mcp_tools: Vec::new(),
            saved_agent: Some(SavedAgentSelection::automation(agent_id)),
        });
    }
    let Some(config) = agent else {
        return Err(SwarmError::invalid_input(
            "a new_session target needs exactly one of agent or agent_id",
        )
        .with_details(serde_json::json!({ "field": "target.agent" })));
    };
    let definition = crate::service::automation_agent::definition_from_inline(config);
    crate::service::automation_agent::ensure_applicable(&definition)?;
    Ok(NewSessionAgent {
        model: Some(definition.model.clone()),
        instructions: definition.instructions.clone(),
        mcp_tools: crate::service::automation_agent::mcp_tools(&definition)?,
        saved_agent: None,
    })
}

async fn deliver_new_session(
    targets: &dyn DeliveryTargets,
    workspace_root: &Path,
    automation: &AutomationRow,
    invocation: &InvocationRow,
) -> DeliveryResult {
    let AutomationTarget::NewSession {
        agent,
        agent_id,
        environment,
        input,
        metadata,
        vault_ids,
        ..
    } = &automation.target
    else {
        unreachable!("deliver_new_session is only called for a new_session target");
    };
    // A saved agent may have been edited after the automation was created; the
    // session create owner re-checks the live definition on the first delivery
    // and freezes it. A retried delivery of the same invocation attaches the
    // stored session and never reads the registry again (`plan §5`).
    let agent = match new_session_agent(agent.as_ref(), agent_id.as_deref()) {
        Ok(agent) => agent,
        Err(error) => return agent_failure(error),
    };
    let text = AutomationInputMessage::join_texts(input);
    if text.trim().is_empty() {
        return DeliveryResult::Failed {
            error: InvocationError::new("invalid_input", "the automation target has no input text"),
            pause: false,
        };
    }
    let logical_id =
        LogicalId::derived_from_idempotency_key(&format!("automation-session:{}", invocation.id));
    // A retried delivery reuses the same session identity and the same input
    // receipt, so it cannot open a second first turn.
    let initial_input_id = input_id_for_key(&logical_id, &format!("automation:{}", invocation.id));
    let cwd = match resolve_cwd(None, workspace_root, &logical_id, true) {
        Ok(cwd) => cwd,
        Err(error) => return classify(error, false),
    };
    let (environment_kind, environment_id) = match environment {
        AutomationEnvironment::None => (EnvironmentKind::None, None),
        AutomationEnvironment::OpenAiHosted { environment_id } => {
            (EnvironmentKind::OpenAiHosted, environment_id.clone())
        }
    };
    let command = CreateSessionCommand {
        logical_id,
        cwd,
        model: agent.model,
        instructions: agent.instructions,
        mcp_tools: agent.mcp_tools,
        metadata: UpdateField::Set(metadata.clone()),
        prompt_cache_options: UpdateField::Keep,
        initial_input: Some(text),
        initial_input_id: Some(initial_input_id),
        saved_agent: agent.saved_agent,
        environment: environment_kind,
        environment_id,
        vault_ids: VaultIds::Replace(vault_ids.clone()),
        vault_allowed_domains: None,
        root_session_id: None,
        defer_initial_turn: true,
    };
    match targets.create_session(command).await {
        Ok(session_id) => DeliveryResult::Completed { session_id },
        Err(error) => agent_failure(error),
    }
}

async fn deliver_existing_session(
    targets: &dyn DeliveryTargets,
    automation: &AutomationRow,
    invocation: &InvocationRow,
) -> DeliveryResult {
    let AutomationTarget::ExistingSession {
        instructions,
        session_id,
        ..
    } = &automation.target
    else {
        unreachable!("deliver_existing_session is only called for an existing_session target");
    };
    let Ok(logical_id) = LogicalId::parse(session_id) else {
        return DeliveryResult::Failed {
            error: InvocationError::new(
                "invalid_session_id",
                "the saved target session id is not a valid session identity",
            ),
            pause: false,
        };
    };
    // The official target projection exposes the session; a session that no
    // longer exists or has failed/stopped pauses the automation. The running
    // case is left to `accept_input`, which answers with its own conflict.
    match targets.session_state(&logical_id).await {
        Err(error) => return classify(error, true),
        Ok(SessionState::Failed | SessionState::Stopped) => return target_session_failed(),
        Ok(_) => {}
    }
    let submission = InputSubmission {
        input_id: input_id_for_key(&logical_id, &format!("automation:{}", invocation.id)),
        kind: InputKind::User,
        mode: InputMode::Turn,
        text: Some(instructions.clone()),
        attachments: Vec::new(),
        plugin_selections: Vec::new(),
        original_draft: None,
    };
    match targets.accept_turn(&logical_id, submission).await {
        Ok(()) => DeliveryResult::Completed {
            session_id: session_id.clone(),
        },
        Err(error) => classify(error, true),
    }
}

fn classify(error: SwarmError, pause_on_missing_target: bool) -> DeliveryResult {
    // A spent input key cannot be retried. Minting a replacement key would
    // silently turn the same invocation into a second execution.
    if error.code() == ErrorCode::QueueUnavailable
        && error
            .details()
            .get("receipt")
            .and_then(serde_json::Value::as_str)
            == Some("failed")
    {
        return permanent(&error);
    }
    match error.kind() {
        ErrorKind::NotFound if pause_on_missing_target => target_session_failed(),
        ErrorKind::Conflict => {
            if error.code() == ErrorCode::TurnInProgress {
                DeliveryResult::Skipped {
                    reason: SkipReason::PendingDelivery,
                }
            } else {
                permanent(&error)
            }
        }
        // `503`, `429` and `502` are the deployment being unavailable, not a
        // rejected message: release the lease and retry (`plan §5.3`).
        ErrorKind::Unavailable | ErrorKind::TooManyRequests | ErrorKind::BadGateway => {
            DeliveryResult::Retry {
                error: InvocationError::new(error.code().as_str(), error.message()),
            }
        }
        _ => permanent(&error),
    }
}

fn permanent(error: &SwarmError) -> DeliveryResult {
    DeliveryResult::Failed {
        error: InvocationError::new(error.code().as_str(), error.message()),
        pause: false,
    }
}

fn target_session_failed() -> DeliveryResult {
    DeliveryResult::Failed {
        error: InvocationError::new(
            "target_session_failed",
            "the target session is missing, failed, or stopped",
        ),
        pause: true,
    }
}

/// A target agent that no longer applies fails this invocation with the stable
/// `agent_config_unsupported` code and leaves the automation active.
///
/// Only this deployment's applicability matrix is rewritten: the error must be
/// a `422` whose `unsupported_contract`/`unsupported_tool` diagnostics point at
/// `target.agent...` (the two constructors use `details.param` and
/// `details.field` respectively). A downstream `422` from the Vault or
/// environment keeps its own code. A registry read that is merely unavailable
/// stays retryable and an unknown saved agent is a terminal `unknown_agent`;
/// neither is `target_session_failed` (`plan §5`).
pub(super) fn agent_failure(error: SwarmError) -> DeliveryResult {
    if is_target_agent_rejection(&error) {
        return DeliveryResult::Failed {
            error: InvocationError::new("agent_config_unsupported", error.message()),
            pause: false,
        };
    }
    classify(error, false)
}

fn is_target_agent_rejection(error: &SwarmError) -> bool {
    if error.kind() != ErrorKind::Unprocessable {
        return false;
    }
    if !matches!(
        error.code(),
        ErrorCode::UnsupportedContract | ErrorCode::UnsupportedTool
    ) {
        return false;
    }
    let details = error.details();
    ["param", "field"].into_iter().any(|key| {
        details
            .get(key)
            .and_then(serde_json::Value::as_str)
            .is_some_and(|path| path.starts_with("target.agent"))
    })
}

#[cfg(test)]
mod tests {
    use super::{agent_failure, classify};
    use crate::domain::{ErrorCode, ErrorKind, SwarmError};

    #[test]
    fn spent_receipts_fail_without_retrying_or_pausing_the_target() {
        let error = SwarmError::queue_unavailable("reserve_turn")
            .with_details(serde_json::json!({"receipt": "failed"}));
        assert!(matches!(
            classify(error, true),
            super::DeliveryResult::Failed { pause: false, .. }
        ));
        let transient = SwarmError::queue_unavailable("put_input");
        assert!(matches!(
            classify(transient, true),
            super::DeliveryResult::Retry { .. }
        ));
    }

    #[test]
    fn transient_deployment_errors_retry_and_other_422_do_not_pause() {
        let unavailable = classify(
            SwarmError::new(
                ErrorKind::Unavailable,
                ErrorCode::UpstreamUnavailable,
                "down",
            ),
            true,
        );
        assert!(matches!(unavailable, super::DeliveryResult::Retry { .. }));

        let unsupported = classify(
            SwarmError::new(
                ErrorKind::Unprocessable,
                ErrorCode::UnsupportedEnvironment,
                "no",
            ),
            true,
        );
        assert!(matches!(
            unsupported,
            super::DeliveryResult::Failed { pause: false, .. }
        ));
    }

    #[test]
    fn agent_resolution_distinguishes_unsupported_from_unavailable() {
        let unsupported = agent_failure(SwarmError::unsupported_contract_field(
            "target.agent.service_tier",
            "priority",
        ));
        match unsupported {
            super::DeliveryResult::Failed { error, pause } => {
                assert_eq!(error.code, "agent_config_unsupported");
                assert!(!pause);
            }
            other => panic!("expected a terminal agent failure, got {other:?}"),
        }

        let unavailable = agent_failure(SwarmError::registry_unavailable("get_agent"));
        assert!(matches!(unavailable, super::DeliveryResult::Retry { .. }));
    }

    #[test]
    fn only_a_missing_existing_session_pauses() {
        let missing = classify(
            SwarmError::new(ErrorKind::NotFound, ErrorCode::UnknownAgent, "gone"),
            true,
        );
        assert!(matches!(
            missing,
            super::DeliveryResult::Failed { pause: true, .. }
        ));
        let missing_new_session = classify(
            SwarmError::new(ErrorKind::NotFound, ErrorCode::UnknownAgent, "gone"),
            false,
        );
        assert!(matches!(
            missing_new_session,
            super::DeliveryResult::Failed { pause: false, .. }
        ));
    }
}
