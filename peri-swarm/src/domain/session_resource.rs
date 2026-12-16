//! Official `AgentSession` resource carried by SSE frames.
//!
//! Split from `official.rs` so the event enum and the session resource stay
//! within the per-file size limit. `official.rs` re-exports this type.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::session::{
    EnvironmentRef, PromptCacheOptions, SessionStatus, SessionView, SpendControl,
};
use crate::domain::session_agent::SessionAgentResource;

/// Official `AgentSession` carried by `agent.session.*` frames.
///
/// Required collections are present but empty; a field the gateway did not
/// record is left as the official default instead of being invented.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OfficialSession {
    pub id: String,
    pub object: String,
    pub status: String,
    pub created_at: i64,
    pub last_active_at: i64,
    #[schema(required = true)]
    pub error: Option<String>,
    pub agent: SessionAgentResource,
    /// Official `AgentSession.environment`: the session's declared/bound
    /// environment. Unknown stays `none` with no id -- never invented.
    pub environment: EnvironmentRef,
    pub metadata: BTreeMap<String, String>,
    /// Optional in `AgentSession`; omitted entirely when the session has no
    /// configured value instead of sending `null`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_options: Option<PromptCacheOptions>,
    pub required_actions: Vec<Value>,
    #[schema(required = true)]
    pub usage: Option<Value>,
    #[serde(default)]
    #[schema(required = true)]
    pub spend_control: SpendControl,
    #[serde(default)]
    #[schema(required = true)]
    pub vault_ids: Vec<String>,
}

impl OfficialSession {
    #[must_use]
    pub fn new(
        session_id: &str,
        status: SessionStatus,
        created_at: i64,
        last_active_at: i64,
        error: Option<String>,
        model: Option<String>,
        instructions: Option<String>,
    ) -> Self {
        Self {
            id: session_id.to_owned(),
            object: "agent.session".to_owned(),
            status: status.as_str().to_owned(),
            created_at,
            last_active_at,
            error,
            agent: SessionAgentResource::root(model, instructions),
            environment: EnvironmentRef::none(),
            metadata: BTreeMap::new(),
            prompt_cache_options: None,
            required_actions: Vec::new(),
            usage: None,
            spend_control: SpendControl::default(),
            vault_ids: Vec::new(),
        }
    }

    /// Replace the root projection with the persisted session snapshot.
    #[must_use]
    pub fn with_agent(mut self, agent: SessionAgentResource) -> Self {
        self.agent = agent;
        self
    }

    /// Fill the current `required_actions` snapshot.
    #[must_use]
    pub fn with_required_actions(mut self, required_actions: Vec<Value>) -> Self {
        self.required_actions = required_actions;
        self
    }

    /// Fill the persisted environment projection (`agent.session.*` snapshots).
    #[must_use]
    pub fn with_environment(mut self, environment: EnvironmentRef) -> Self {
        self.environment = environment;
        self
    }

    /// 填入持久挂载的公开 Vault ID（不代表对应资源仍存在）。
    #[must_use]
    pub fn with_vault_ids(mut self, vault_ids: Vec<String>) -> Self {
        self.vault_ids = vault_ids;
        self
    }

    /// Fill the caller's persisted metadata (`agent.session.idle/failed`).
    #[must_use]
    pub fn with_metadata(mut self, metadata: BTreeMap<String, String>) -> Self {
        self.metadata = metadata;
        self
    }

    /// Fill the persisted session-default prompt cache lifetime.
    #[must_use]
    pub fn with_prompt_cache_options(
        mut self,
        prompt_cache_options: Option<PromptCacheOptions>,
    ) -> Self {
        self.prompt_cache_options = prompt_cache_options;
        self
    }

    /// Project the public `SessionView` into the official session snapshot.
    ///
    /// `POST /sessions?stream=true` has no store read at this layer; the create
    /// result already carries the persisted projection. Only fields the gateway
    /// actually recorded are copied; an unknown environment stays `none`.
    #[must_use]
    pub fn from_session_view(view: &SessionView) -> Self {
        Self {
            id: view.id.clone(),
            object: "agent.session".to_owned(),
            status: view.status.as_str().to_owned(),
            created_at: view.created_at,
            last_active_at: view.last_active_at,
            error: view.error.clone(),
            agent: view.agent.clone(),
            environment: view.environment.clone(),
            metadata: view.metadata.clone(),
            prompt_cache_options: view.prompt_cache_options,
            required_actions: view.required_actions.clone(),
            usage: view.usage.clone(),
            spend_control: view.spend_control,
            vault_ids: view.vault_ids.clone(),
        }
    }
}
