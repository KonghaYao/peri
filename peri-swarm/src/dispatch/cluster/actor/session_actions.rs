//! Rivet 会话生命周期与只读 overlay action；编解码和公开 action 名保持在同一边界。

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use rivetkit::{prelude::Result, Ctx, Handler};
use serde::{Deserialize, Serialize};

use super::{envelope, ActionEnvelope, SwarmActor};
use crate::domain::{EnvironmentKind, McpToolSpec, SessionDeleted, SessionView};
use crate::service::{
    CreateSessionCommand, CreateSessionResult, SessionCommands, SessionOverlay,
    SessionUpdateCommand,
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReadHistory {
    pub logical_id: String,
    pub query: crate::domain::HistoryQuery,
}

impl rivetkit::Action for ReadHistory {
    type Output = ActionEnvelope<crate::domain::HistoryPage>;
    const NAME: &'static str = "read_history";
}

impl Handler<ReadHistory> for SwarmActor {
    async fn handle(
        self: Arc<Self>,
        _ctx: Ctx<Self>,
        action: ReadHistory,
    ) -> Result<ActionEnvelope<crate::domain::HistoryPage>> {
        let id = match self.check_logical_id(&action.logical_id) {
            Ok(id) => id,
            Err(error) => return Ok(envelope(Err(error))),
        };
        Ok(envelope(self.service.read_history(&id, action.query).await))
    }
}

/// Create (or reopen) the session this actor hosts.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Create {
    pub logical_id: String,
    pub cwd: String,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub instructions: Option<String>,
    /// Caller-declared MCP tools, already normalized by the HTTP layer.
    #[serde(default)]
    pub mcp_tools: Vec<McpToolSpec>,
    /// Tri-state so an attach can distinguish omission from an explicit empty
    /// value (see [`CreateSessionCommand::metadata_conflicts_with`]). Omitted
    /// keeps the stored value across the action hop, so `Keep` must not be
    /// serialized as `null`.
    #[serde(default, skip_serializing_if = "crate::service::UpdateField::is_keep")]
    pub metadata: crate::service::UpdateField<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "crate::service::UpdateField::is_keep")]
    pub prompt_cache_options: crate::service::UpdateField<crate::domain::PromptCacheOptions>,
    #[serde(default)]
    pub initial_input: Option<String>,
    /// Idempotency receipt key of `initial_input`; `None` keeps the
    /// best-effort semantics of an interactive create.
    #[serde(default)]
    pub initial_input_id: Option<String>,
    /// Saved-agent selector. `default` keeps an action without the field (and
    /// therefore without a saved reference) decodable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub saved_agent: Option<crate::domain::SavedAgentSelection>,
    pub environment: EnvironmentKind,
    /// Caller-supplied hosted environment id (S8a3a); `None` mints one.
    #[serde(default)]
    pub environment_id: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "crate::vaults::session::VaultIds::is_keep"
    )]
    pub vault_ids: crate::vaults::session::VaultIds,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_allowed_domains: Option<Vec<String>>,
    /// Reserved by the gateway before routing; `None` keeps S4 behavior.
    #[serde(default)]
    pub root_session_id: Option<String>,
    /// Internal (`stream:true`): record the initial input but answer the action
    /// before the first turn runs. The actor then schedules the turn with
    /// `ctx.wait_until`, so the gateway can return the SSE response first.
    #[serde(default)]
    pub defer_initial_turn: bool,
}

impl rivetkit::Action for Create {
    type Output = ActionEnvelope<CreateSessionResult>;

    const NAME: &'static str = "create";
}

impl Handler<Create> for SwarmActor {
    async fn handle(
        self: Arc<Self>,
        ctx: Ctx<Self>,
        action: Create,
    ) -> Result<ActionEnvelope<CreateSessionResult>> {
        let logical_id = match self.check_logical_id(&action.logical_id) {
            Ok(logical_id) => logical_id,
            Err(error) => return Ok(envelope(Err(error))),
        };
        let command = CreateSessionCommand {
            logical_id,
            cwd: PathBuf::from(action.cwd),
            model: action.model,
            instructions: action.instructions,
            mcp_tools: action.mcp_tools,
            metadata: action.metadata,
            prompt_cache_options: action.prompt_cache_options,
            initial_input: action.initial_input,
            initial_input_id: action.initial_input_id,
            saved_agent: action.saved_agent,
            environment: action.environment,
            environment_id: action.environment_id,
            vault_ids: action.vault_ids,
            vault_allowed_domains: action.vault_allowed_domains,
            root_session_id: action.root_session_id,
            defer_initial_turn: action.defer_initial_turn,
        };
        // A create may run an initial turn: hold the actor awake for the
        // durable half (`design §6.3`). A deferred turn is registered inside
        // the executor's handoff before this action replies, so no pending work
        // crosses the action envelope.
        let result = ctx.keep_awake(self.service.create_session(command)).await;
        match result {
            Ok(result) => Ok(envelope(Ok(result))),
            Err(error) => Ok(envelope(Err(error))),
        }
    }
}

/// Current session view.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Get {
    pub logical_id: String,
}

impl rivetkit::Action for Get {
    type Output = ActionEnvelope<SessionView>;

    const NAME: &'static str = "get";
}

impl Handler<Get> for SwarmActor {
    async fn handle(
        self: Arc<Self>,
        _ctx: Ctx<Self>,
        action: Get,
    ) -> Result<ActionEnvelope<SessionView>> {
        let logical_id = match self.check_logical_id(&action.logical_id) {
            Ok(logical_id) => logical_id,
            Err(error) => return Ok(envelope(Err(error))),
        };
        Ok(envelope(self.service.get_session(&logical_id).await))
    }
}

/// `POST /sessions/{id}` (`sessions.update`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    pub logical_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_tools: Option<Vec<McpToolSpec>>,
    /// Omitted keeps the stored map; `null` or `{}` clears it.
    #[serde(default, skip_serializing_if = "crate::service::UpdateField::is_keep")]
    pub metadata: crate::service::UpdateField<BTreeMap<String, String>>,
    /// Omitted keeps the stored value; `null` clears it. The field must be
    /// omitted, not sent as `null`, when the patch keeps the value.
    #[serde(default, skip_serializing_if = "crate::service::UpdateField::is_keep")]
    pub prompt_cache_options: crate::service::UpdateField<crate::domain::PromptCacheOptions>,
    #[serde(
        default,
        skip_serializing_if = "crate::vaults::session::VaultIds::is_keep"
    )]
    pub vault_ids: crate::vaults::session::VaultIds,
}

impl rivetkit::Action for Update {
    type Output = ActionEnvelope<SessionView>;

    const NAME: &'static str = "update";
}

impl Handler<Update> for SwarmActor {
    async fn handle(
        self: Arc<Self>,
        _ctx: Ctx<Self>,
        action: Update,
    ) -> Result<ActionEnvelope<SessionView>> {
        let logical_id = match self.check_logical_id(&action.logical_id) {
            Ok(logical_id) => logical_id,
            Err(error) => return Ok(envelope(Err(error))),
        };
        let command = SessionUpdateCommand {
            model: action.model,
            mcp_tools: action.mcp_tools,
            metadata: action.metadata,
            prompt_cache_options: action.prompt_cache_options,
            vault_ids: action.vault_ids,
        };
        Ok(envelope(
            self.service.update_session(&logical_id, command).await,
        ))
    }
}

/// `DELETE /sessions/{id}` (`sessions.delete`).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Delete {
    pub logical_id: String,
}

impl rivetkit::Action for Delete {
    type Output = ActionEnvelope<SessionDeleted>;

    const NAME: &'static str = "delete";
}

impl Handler<Delete> for SwarmActor {
    async fn handle(
        self: Arc<Self>,
        ctx: Ctx<Self>,
        action: Delete,
    ) -> Result<ActionEnvelope<SessionDeleted>> {
        let logical_id = match self.check_logical_id(&action.logical_id) {
            Ok(logical_id) => logical_id,
            Err(error) => return Ok(envelope(Err(error))),
        };
        let result = self.service.delete_session(&logical_id).await;
        match result {
            Ok(()) => {
                // The rows are gone and an in-process host may still hold an
                // idle ACP child or an old broadcast hub. Destroying the actor
                // makes the next create a fresh generation with no stale
                // memory; the action reply is sent before the stop is applied.
                let stop = ctx.clone();
                ctx.wait_until(async move {
                    if let Err(error) = stop.destroy() {
                        tracing::warn!(error = %error, "swarm actor could not be destroyed after delete");
                    }
                });
                Ok(envelope(Ok(SessionDeleted::new(logical_id.as_str()))))
            }
            Err(error) => Ok(envelope(Err(error))),
        }
    }
}

/// Live approval/recovery snapshot for the `sessions.list` overlay.
///
/// The probe is a read: the actor never attaches a host to answer it, and a key
/// without a live runtime answers an empty snapshot.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Overlay {
    pub logical_id: String,
}

impl rivetkit::Action for Overlay {
    type Output = ActionEnvelope<SessionOverlay>;

    const NAME: &'static str = "overlay";
}

impl Handler<Overlay> for SwarmActor {
    async fn handle(
        self: Arc<Self>,
        _ctx: Ctx<Self>,
        action: Overlay,
    ) -> Result<ActionEnvelope<SessionOverlay>> {
        let logical_id = match self.check_logical_id(&action.logical_id) {
            Ok(logical_id) => logical_id,
            Err(error) => return Ok(envelope(Err(error))),
        };
        // `None` (no live host) flattens to the empty snapshot so the wire
        // payload has one shape; an empty snapshot changes no list row.
        Ok(envelope(
            self.service
                .live_overlay(&logical_id)
                .await
                .map(Option::unwrap_or_default),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::Create;
    use crate::domain::UpdateField;

    fn action(value: serde_json::Value) -> Create {
        serde_json::from_value(value).expect("create action")
    }

    #[test]
    fn create_action_round_trips_the_saved_agent_selector_and_initial_input_id() {
        let action = action(serde_json::json!({
            "logicalId": "agent-01",
            "cwd": "/tmp",
            "environment": "none",
            "initialInputId": "input-1",
            "savedAgent": {
                "id": "agent_saved",
                "overrides": {
                    "instructions": null,
                    "tools": [],
                    "serviceTier": "auto"
                },
                "source": "http"
            }
        }));
        assert_eq!(action.initial_input_id.as_deref(), Some("input-1"));
        let selection = action.saved_agent.as_ref().expect("selector");
        assert_eq!(selection.id, "agent_saved");
        assert!(matches!(
            selection.overrides.instructions,
            UpdateField::Clear
        ));
        assert!(matches!(
            &selection.overrides.tools,
            UpdateField::Set(tools) if tools.is_empty()
        ));
        assert_eq!(
            selection.overrides.service_tier,
            UpdateField::Set(crate::domain::ServiceTier::Auto)
        );

        let encoded = serde_json::to_value(&action).expect("encode");
        assert_eq!(encoded["initialInputId"], "input-1");
        assert_eq!(encoded["savedAgent"]["id"], "agent_saved");
        assert_eq!(encoded["savedAgent"]["overrides"]["serviceTier"], "auto");
        assert!(encoded["savedAgent"]["overrides"]["instructions"].is_null());
        // Keep is omitted, so the no-reference shape is not invented.
        assert!(encoded["savedAgent"]["overrides"].get("model").is_none());
    }

    #[test]
    fn an_action_without_a_selector_stays_decodable() {
        let action = action(serde_json::json!({
            "logicalId": "agent-01",
            "cwd": "/tmp",
            "environment": "none"
        }));
        assert!(action.saved_agent.is_none());
        let encoded = serde_json::to_value(&action).expect("encode");
        assert!(encoded.get("savedAgent").is_none());
    }
}
