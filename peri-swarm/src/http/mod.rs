//! HTTP contract: the `/v1/agents` routes, the opt-in OpenAI-compatible
//! passthrough, auth, errors, and SSE. The passthrough lives in [`openai`].
//!
//! The router only knows [`SwarmService`], [`crate::config::SwarmConfig`] and
//! the resolved passthrough configuration.
//! It never constructs a fake or branches on implementation type; S4 plugs in
//! the actor-backed service through [`AppState`].

mod agent_request;
mod agents;
mod artifacts;
mod auth;
mod automation_request;
mod automations;
mod error;
mod handlers;
mod history;
mod internal_artifacts;
pub mod openai;
pub mod request;
mod session_vaults;
mod sse;
#[cfg(feature = "telemetry")]
mod telemetry;
mod template_request;
mod templates;
mod vault_request;
mod vaults;

use std::sync::Arc;

use axum::extract::DefaultBodyLimit;
use axum::middleware;
use axum::routing::{get, post};
use axum::Router;

use crate::artifacts::ArtifactService;
use crate::config::SwarmConfig;
use crate::domain::SwarmError;
use crate::service::SwarmService;
use crate::store::{AgentStore, AutomationStore, SwarmStore, TemplateStore};
#[cfg(feature = "telemetry")]
use crate::telemetry::HttpTelemetry;
use crate::vaults::VaultService;

pub const CONTRACT_VERSION: &str = "1";
pub const CONTRACT_HEADER: &str = "x-peri-swarm-contract";
pub const EXPECT_HEADER: &str = "x-peri-swarm-expect";
pub const OPENAI_BETA_HEADER: &str = "openai-beta";

/// Request bodies are capped at the sandbox service's 8 MiB (`design §2.1`).
pub const MAX_BODY_BYTES: usize = 8 * 1024 * 1024;
pub use internal_artifacts::MAX_MCP_BODY_BYTES;
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;
pub const MAX_INSTRUCTIONS_BYTES: usize = 64 * 1024;
pub const MAX_MODEL_BYTES: usize = 256;

#[derive(Clone)]
pub struct AppState {
    service: Arc<dyn SwarmService>,
    config: Arc<SwarmConfig>,
    #[cfg(feature = "telemetry")]
    telemetry: Option<HttpTelemetry>,
    /// Opt-in OpenAI-compatible passthrough (`PERI_SWARM_OPENAI_PASSTHROUGH`).
    /// `None` keeps both routes at a stated `404 passthrough_disabled`.
    openai_passthrough: Option<Arc<openai::OpenAiPassthrough>>,
    vaults: Option<Arc<VaultService>>,
    /// Session artifact service. `None` keeps the four artifact routes at
    /// `503 storage_unavailable`.
    artifacts: Option<Arc<ArtifactService>>,
    /// Saved Agents / environment templates / automations registry.
    ///
    /// `None` keeps every registry route at `503 registry_unavailable`: the
    /// process never fabricates an empty registry.
    registry: Option<Arc<Registry>>,
}

/// The state store seen through the narrow Agents-registry ports.
///
/// The router receives the deployment's single `SwarmStore` handle; each
/// surface asks for the port it needs so a store that does not implement one
/// fails closed instead of falling back to the session tables.
pub struct Registry {
    store: Arc<dyn SwarmStore>,
}

impl Registry {
    #[must_use]
    pub fn new(store: Arc<dyn SwarmStore>) -> Self {
        Self { store }
    }

    pub(crate) fn agents(&self) -> Result<&dyn AgentStore, SwarmError> {
        self.store.swarm_agents().map_err(|error| {
            tracing::warn!(error = %error, "agents registry port is unavailable");
            SwarmError::registry_unavailable("agents")
        })
    }

    pub(crate) fn templates(&self) -> Result<&dyn TemplateStore, SwarmError> {
        self.store.swarm_templates().map_err(|error| {
            tracing::warn!(error = %error, "environment template port is unavailable");
            SwarmError::registry_unavailable("templates")
        })
    }

    pub(crate) fn automations(&self) -> Result<&dyn AutomationStore, SwarmError> {
        self.store.swarm_automations().map_err(|error| {
            tracing::warn!(error = %error, "automation port is unavailable");
            SwarmError::registry_unavailable("automations")
        })
    }
}

impl AppState {
    #[must_use]
    pub fn new(service: Arc<dyn SwarmService>, config: Arc<SwarmConfig>) -> Self {
        Self {
            service,
            config,
            #[cfg(feature = "telemetry")]
            telemetry: None,
            openai_passthrough: None,
            vaults: None,
            artifacts: None,
            registry: None,
        }
    }

    /// Attach the deployment's state store as the Agents registry. Without it
    /// `/v1/agents` and the template routes answer `503 registry_unavailable`.
    #[must_use]
    pub fn with_registry(mut self, store: Arc<dyn SwarmStore>) -> Self {
        self.registry = Some(Arc::new(Registry::new(store)));
        self
    }

    /// Attach the resolved OpenAI-compatible passthrough. Without it the two
    /// routes answer `404 passthrough_disabled`; the rest of the router does
    /// not change.
    #[must_use]
    pub fn with_openai_passthrough(mut self, passthrough: openai::OpenAiPassthrough) -> Self {
        self.openai_passthrough = Some(Arc::new(passthrough));
        self
    }

    /// Attach the session artifact service. Without one every artifact route
    /// answers `503 storage_unavailable`; the rest of the router is unchanged.
    #[must_use]
    pub fn with_artifacts(mut self, artifacts: Arc<ArtifactService>) -> Self {
        self.artifacts = Some(artifacts);
        self
    }

    /// Attach the deployment-level Vault service. Without one every Vault route
    /// fails closed with `503 vaults_disabled`; the session contract is unchanged.
    #[must_use]
    pub fn with_vaults(mut self, vaults: Arc<VaultService>) -> Self {
        self.vaults = Some(vaults);
        self
    }

    /// Attach the HTTP telemetry handle. Without one the router is byte-for-byte
    /// the pre-telemetry router: no middleware, no metric/log side effects.
    #[must_use]
    #[cfg(feature = "telemetry")]
    pub fn with_telemetry(mut self, telemetry: HttpTelemetry) -> Self {
        self.telemetry = Some(telemetry);
        self
    }

    /// Attach an optional handle (the process passes whatever `telemetry::init`
    /// produced; tests pass `None` for the disabled path).
    #[must_use]
    #[cfg(feature = "telemetry")]
    pub fn with_optional_telemetry(mut self, telemetry: Option<HttpTelemetry>) -> Self {
        self.telemetry = telemetry;
        self
    }

    #[must_use]
    pub fn service(&self) -> &Arc<dyn SwarmService> {
        &self.service
    }

    #[must_use]
    pub fn config(&self) -> &SwarmConfig {
        &self.config
    }

    #[must_use]
    #[cfg(feature = "telemetry")]
    pub fn telemetry(&self) -> Option<&HttpTelemetry> {
        self.telemetry.as_ref()
    }

    #[must_use]
    pub fn openai_passthrough(&self) -> Option<&openai::OpenAiPassthrough> {
        self.openai_passthrough.as_deref()
    }

    /// Session artifact service handle shared with the later MCP surface.
    /// `None` means the deployment did not configure an artifact backend.
    #[must_use]
    pub fn artifacts(&self) -> Option<&Arc<ArtifactService>> {
        self.artifacts.as_ref()
    }

    /// `None` means the process did not attach a Vault service; all Vault routes
    /// report `503 vaults_disabled`.
    #[must_use]
    pub fn vaults(&self) -> Option<&Arc<VaultService>> {
        self.vaults.as_ref()
    }

    /// Registry handle; a missing one is the stated `503 registry_unavailable`
    /// (never an empty list).
    pub(crate) fn registry(&self) -> Result<&Registry, SwarmError> {
        self.registry
            .as_deref()
            .ok_or_else(|| SwarmError::registry_unavailable("registry"))
    }
}

impl std::fmt::Debug for AppState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut state = f.debug_struct("AppState");
        #[cfg(feature = "telemetry")]
        state.field("telemetry", &self.telemetry.is_some());
        state
            .field("bind_addr", &self.config.bind_addr)
            .field("openai_passthrough", &self.openai_passthrough.is_some())
            .field("vaults", &self.vaults.is_some())
            .field("artifacts", &self.artifacts.is_some())
            .field("registry", &self.registry.is_some())
            .finish_non_exhaustive()
    }
}

/// Build the gateway router.
///
/// `/healthz` is the one route outside the contract/bearer gate: a supervisor
/// must be able to probe the listener without a deployment secret, and the
/// response is a constant that contains no session fact (S6b).
pub fn build_router(state: AppState) -> Router {
    // Embedders may serve both surfaces on a trusted listener.
    gateway_router(state.clone()).merge(artifact_router(state))
}

pub(crate) fn artifact_router(state: AppState) -> Router {
    Router::new()
        .route(
            internal_artifacts::ROUTE_PATH,
            post(internal_artifacts::mcp),
        )
        .layer(DefaultBodyLimit::max(
            internal_artifacts::MAX_MCP_BODY_BYTES,
        ))
        .layer(middleware::from_fn_with_state(
            state.clone(),
            internal_artifacts::guard,
        ))
        .with_state(state)
}

pub(crate) fn gateway_router(state: AppState) -> Router {
    // Vault REST 子树：十个官方操作。体上限更小（256 KiB）；未支持方法也返回
    // 固定 JSON 信封。子树在 `auth::guard` 覆盖范围内，门禁先于提取发生。
    let vault_routes: Router<AppState> = Router::new()
        .route(
            "/v1/vaults",
            get(vaults::list_vaults)
                .post(vaults::create_vault)
                .fallback(vaults::method_not_allowed),
        )
        .route(
            "/v1/vaults/{vault_id}",
            get(vaults::get_vault)
                .post(vaults::update_vault)
                .delete(vaults::delete_vault)
                .fallback(vaults::method_not_allowed),
        )
        .route(
            "/v1/vaults/{vault_id}/credentials",
            get(vaults::list_credentials)
                .post(vaults::create_credential)
                .fallback(vaults::method_not_allowed),
        )
        .route(
            "/v1/vaults/{vault_id}/credentials/{credential_id}",
            get(vaults::get_credential)
                .post(vaults::update_credential)
                .delete(vaults::delete_credential)
                .fallback(vaults::method_not_allowed),
        )
        .layer(DefaultBodyLimit::max(vaults::MAX_BODY_BYTES));
    // Saved Agents registry and environment templates. These routes sit under
    // the same Bearer gate and 8 MiB body limit as every other data route; an
    // unsupported method on a registered path keeps the JSON error envelope
    // instead of axum's empty `405`.
    let registry_routes: Router<AppState> = Router::new()
        .route(
            "/v1/agents",
            get(agents::list_agents).post(agents::create_agent),
        )
        .route(
            "/v1/agents/environments/templates",
            get(templates::list_templates).post(templates::create_template),
        )
        .route(
            "/v1/agents/environments/templates/{environment_template_id}",
            get(templates::get_template)
                .post(templates::update_template)
                .delete(templates::delete_template),
        )
        .route(
            "/v1/agents/automations",
            get(automations::list_automations).post(automations::create_automation),
        )
        .route(
            "/v1/agents/automations/{automation_id}",
            get(automations::get_automation)
                .post(automations::update_automation)
                .delete(automations::delete_automation),
        )
        .route(
            "/v1/agents/automations/{automation_id}/pause",
            post(automations::pause_automation),
        )
        .route(
            "/v1/agents/automations/{automation_id}/resume",
            post(automations::resume_automation),
        )
        .route(
            "/v1/agents/automations/{automation_id}/invocations",
            get(automations::list_invocations).post(automations::trigger_invocation),
        )
        .route(
            "/v1/agents/automations/{automation_id}/invocations/{invocation_id}",
            get(automations::get_invocation),
        )
        .route(
            "/v1/agents/{agent_id}",
            get(agents::get_agent)
                .post(agents::update_agent)
                .delete(agents::delete_agent),
        );
    let sessions = Router::new()
        .merge(vault_routes)
        .merge(registry_routes)
        // Reserve the official store names before a dynamic agent-id match.
        .route(
            "/v1/agents/history_stores",
            get(handlers::unsupported_resource).post(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/history_stores/{store_id}",
            get(handlers::unsupported_resource)
                .post(handlers::unsupported_resource)
                .delete(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/history_stores/{store_id}/sessions",
            get(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/memory_stores",
            get(handlers::unsupported_resource).post(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}",
            get(handlers::unsupported_resource).post(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}/notes",
            get(handlers::unsupported_resource).post(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/memory_stores/{store_id}/notes/{note_id}",
            get(handlers::unsupported_resource)
                .post(handlers::unsupported_resource)
                .delete(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/outcomes/{outcome_id}/evaluations",
            get(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/outcomes/{outcome_id}/evaluations/{evaluation_id}",
            get(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/sessions",
            get(handlers::list_sessions).post(handlers::create_session),
        )
        // Cross-session token report for the Agent metrics page; registered in
        // the auth-guarded router like every other data route.
        .route("/v1/agents/metrics", get(handlers::get_agent_metrics))
        // 官方 environments 支持 create/retrieve/list 与 files create/list；
        // Peri 扩展 DELETE 仅停止沙箱。
        .route(
            "/v1/agents/environments",
            get(handlers::list_environments).post(handlers::create_environment),
        )
        .route(
            "/v1/agents/environments/{environment_id}",
            get(handlers::get_environment).delete(handlers::delete_environment),
        )
        .route(
            "/v1/agents/environments/{environment_id}/files",
            get(handlers::list_environment_files).post(handlers::create_environment_file),
        )
        .route(
            "/v1/agents/sessions/{logical_id}",
            get(handlers::get_session)
                // Official `sessions.update` is `POST /agents/sessions/{id}`
                // (`sessions.js` in `openai@7.60.0`), not PATCH.
                .post(handlers::update_session)
                .delete(handlers::delete_session),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/events",
            post(handlers::submit_event).get(handlers::stream_events),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/items",
            get(handlers::list_items),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/turns",
            get(handlers::list_turns),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/turns/{turn_id}",
            get(handlers::get_turn),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/turns/{turn_id}/items",
            get(history::turn_items),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/traces",
            get(handlers::unsupported_resource).post(handlers::unsupported_resource),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/artifacts",
            get(artifacts::list_artifacts),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}",
            get(artifacts::get_artifact).delete(artifacts::delete_artifact),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/artifacts/{artifact_id}/content",
            get(artifacts::get_artifact_content),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/subagents",
            get(handlers::list_subagents),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}",
            get(handlers::get_subagent),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/items",
            get(history::subagent_items),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/turns",
            get(history::subagent_turns),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/turns/{turn_id}",
            get(history::subagent_turn),
        )
        .route(
            "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}/turns/{turn_id}/items",
            get(history::subagent_turn_items),
        )
        .method_not_allowed_fallback(error::method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), auth::guard));
    // OpenAI-compatible passthrough (opt-in): the same Bearer gate as every
    // data route. The handlers answer `404 passthrough_disabled` when the
    // deployment did not attach a configuration. No other path is proxied.
    let openai_compat = Router::new()
        .route("/v1/chat/completions", post(openai::chat_completions))
        .route("/v1/models", get(openai::list_models))
        .method_not_allowed_fallback(error::method_not_allowed)
        .layer(DefaultBodyLimit::max(MAX_BODY_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), auth::guard));
    #[cfg(feature = "telemetry")]
    let layer_state = state.clone();
    let router = Router::new()
        .route("/healthz", get(handlers::healthz))
        .merge(sessions)
        .merge(openai_compat)
        .fallback(error::unknown_route)
        .with_state(state);
    #[cfg(feature = "telemetry")]
    let router = if layer_state.telemetry().is_some() {
        // Outermost layer: it observes unmatched paths and auth rejections too,
        // and it ends at the response headers (the SSE body is never wrapped).
        router.layer(middleware::from_fn_with_state(
            layer_state,
            telemetry::observe,
        ))
    } else {
        router
    };
    router
}
