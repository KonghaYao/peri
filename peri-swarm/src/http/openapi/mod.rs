//! OpenAPI 3.2 document for the peri-swarm HTTP surface.
//!
//! The serving router in [`super::build_router`] is unchanged. This module
//! collects the same handlers through `utoipa-axum` into a specification-only
//! router, so runtime routing, middleware order and fallbacks stay untouched.

pub mod registry_schemas;
pub mod schemas;
pub mod session_schemas;
pub mod sse_schemas;
pub mod vault_schemas;

use utoipa::openapi::security::{HttpAuthScheme, HttpBuilder, SecurityScheme};
use utoipa::{Modify, OpenApi};
use utoipa_axum::router::OpenApiRouter;
use utoipa_axum::routes;

use super::AppState;

pub use registry_schemas::*;
pub use schemas::*;
pub use session_schemas::*;
pub use sse_schemas::*;
pub use vault_schemas::*;

/// Adds the deployment Bearer scheme referenced by the global requirement.
struct BearerAuth;

impl Modify for BearerAuth {
    fn modify(&self, openapi: &mut utoipa::openapi::OpenApi) {
        if let Some(components) = openapi.components.as_mut() {
            components.add_security_scheme(
                "bearerAuth",
                SecurityScheme::Http(
                    HttpBuilder::new()
                        .scheme(HttpAuthScheme::Bearer)
                        .description(Some(
                            "Deployment API key from PERI_SWARM_API_KEY, sent as `Authorization: Bearer <key>`.",
                        ))
                        .build(),
                ),
            );
        }
    }
}

#[derive(OpenApi)]
#[openapi(
    info(
        title = "Peri Swarm Gateway API",
        version = "0.2.0",
        description = "OpenAI Managed Agents compatible HTTP and SSE surface served by peri-swarm.\n\nCommon contract: every route except GET /healthz requires `Authorization: Bearer <PERI_SWARM_API_KEY>`. An optional `x-peri-swarm-expect` header must be exactly `1` when present (otherwise 409 `unsupported_contract`). An optional `OpenAI-Beta` header must be `agents=v1` when present; it is required on /v1/vaults routes and for Vault intent in session create/update (otherwise 400 `unsupported_beta`). Guarded responses carry `x-peri-swarm-contract: 1`; Vault responses also carry `Cache-Control: no-store`. Unsupported methods on guarded registered paths return a JSON 405 envelope, while unsupported methods on /healthz get axum's default empty-body 405. The 12 official placeholder routes returning 404 `unsupported_contract` (`traces`, `artifacts`, `turns/{turn_id}/items`, subagent items/turns) are intentionally not included in this document."
    ),
    version = "3.2.0",
    modifiers(&BearerAuth),
    components(schemas(sse_schemas::SseFrame)),
    security(("bearerAuth" = [])),
    tags(
        (name = "health", description = "Listener liveness"),
        (name = "sessions", description = "Managed Agents sessions, items, turns and events"),
        (name = "environments", description = "Hosted environments and workspace files"),
        (name = "agents", description = "Saved Agents registry"),
        (name = "templates", description = "Environment templates registry"),
        (name = "automations", description = "Automations and invocation records"),
        (name = "vaults", description = "Vault and credential REST surface"),
        (name = "openai", description = "Opt-in OpenAI-compatible passthrough"),
    ),
)]
struct Base;

/// Build the OpenAPI 3.2 document from the annotated handlers.
#[must_use]
pub fn spec() -> utoipa::openapi::OpenApi {
    let router: OpenApiRouter<AppState> = OpenApiRouter::with_openapi(Base::openapi())
        .routes(routes!(super::handlers::healthz))
        // sessions, events, items, turns, subagents, metrics
        .routes(routes!(super::handlers::create_session))
        .routes(routes!(super::handlers::list_sessions))
        .routes(routes!(super::handlers::get_session))
        .routes(routes!(super::handlers::update_session))
        .routes(routes!(super::handlers::delete_session))
        .routes(routes!(super::handlers::submit_event))
        .routes(routes!(super::handlers::stream_events))
        .routes(routes!(super::handlers::list_items))
        .routes(routes!(super::handlers::list_turns))
        .routes(routes!(super::handlers::get_turn))
        .routes(routes!(super::handlers::list_subagents))
        .routes(routes!(super::handlers::get_subagent))
        .routes(routes!(super::handlers::get_agent_metrics))
        // environments and files
        .routes(routes!(super::handlers::create_environment))
        .routes(routes!(super::handlers::list_environments))
        .routes(routes!(super::handlers::get_environment))
        .routes(routes!(super::handlers::delete_environment))
        .routes(routes!(super::handlers::create_environment_file))
        .routes(routes!(super::handlers::list_environment_files))
        // registry: saved agents, templates, automations
        .routes(routes!(super::agents::create_agent))
        .routes(routes!(super::agents::list_agents))
        .routes(routes!(super::agents::get_agent))
        .routes(routes!(super::agents::update_agent))
        .routes(routes!(super::agents::delete_agent))
        .routes(routes!(super::templates::create_template))
        .routes(routes!(super::templates::list_templates))
        .routes(routes!(super::templates::get_template))
        .routes(routes!(super::templates::update_template))
        .routes(routes!(super::templates::delete_template))
        .routes(routes!(super::automations::create_automation))
        .routes(routes!(super::automations::list_automations))
        .routes(routes!(super::automations::get_automation))
        .routes(routes!(super::automations::update_automation))
        .routes(routes!(super::automations::delete_automation))
        .routes(routes!(super::automations::pause_automation))
        .routes(routes!(super::automations::resume_automation))
        .routes(routes!(super::automations::trigger_invocation))
        .routes(routes!(super::automations::list_invocations))
        .routes(routes!(super::automations::get_invocation))
        // vaults
        .routes(routes!(super::vaults::create_vault))
        .routes(routes!(super::vaults::list_vaults))
        .routes(routes!(super::vaults::get_vault))
        .routes(routes!(super::vaults::update_vault))
        .routes(routes!(super::vaults::delete_vault))
        .routes(routes!(super::vaults::create_credential))
        .routes(routes!(super::vaults::list_credentials))
        .routes(routes!(super::vaults::get_credential))
        .routes(routes!(super::vaults::update_credential))
        .routes(routes!(super::vaults::delete_credential))
        // OpenAI-compatible passthrough
        .routes(routes!(super::openai::list_models))
        .routes(routes!(super::openai::chat_completions));
    let mut api = router.into_openapi();
    if api
        .info
        .license
        .as_ref()
        .is_some_and(|license| license.name.is_empty())
    {
        api.info.license = None;
    }
    tighten_sse_payload_schemas(&mut api);
    api
}

/// `ItemView` and `ItemDelta` serialize disjoint field sets. utoipa 6 has no
/// container-level `additional_properties` override, so mark both strict here:
/// a persisted `ItemView` must not also satisfy the `ItemDelta` branch.
fn tighten_sse_payload_schemas(api: &mut utoipa::openapi::OpenApi) {
    let Some(components) = api.components.as_mut() else {
        return;
    };
    for name in ["ItemView", "ItemDelta"] {
        if let Some(utoipa::openapi::RefOr::T(utoipa::openapi::Schema::Object(object))) =
            components.schemas.get_mut(name)
        {
            object.additional_properties = Some(Box::new(
                utoipa::openapi::schema::AdditionalProperties::FreeForm(false),
            ));
        }
    }
}

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
