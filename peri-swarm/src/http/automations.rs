//! Automation HTTP surface (`/v1/agents/automations`).
//!
//! The switch is checked before the registry: when
//! `PERI_SWARM_AUTOMATIONS_ENABLED=false` every route answers
//! `503 automations_disabled` and the process runs no scheduler, while Agents
//! and environment templates stay available (`plan §5.6`).

use super::error::Path;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::agent_request::read_object;
use super::error::from_bytes_rejection;
use super::{automation_request, AppState, Registry};
use crate::domain::SwarmError;
use crate::service::automations as automations_service;

/// The feature gate plus the registry handle: a disabled deployment refuses
/// with the stated code instead of pretending the route does not exist.
fn registry(state: &AppState) -> Result<&Registry, SwarmError> {
    if !state.config().automations.enabled {
        return Err(SwarmError::automations_disabled());
    }
    state.registry()
}

/// `POST /v1/agents/automations`: `201 Automation`.
#[utoipa::path(
    post,
    path = "/v1/agents/automations",
    operation_id = "createAutomation",
    tag = "automations",
    request_body(
        content = crate::http::openapi::registry_schemas::AutomationCreateRequest,
        description = "Automation schedule, target, and delivery input; `type` selects `periodic` or `once`."
    ),
    responses(
        (status = 201, description = "Automation created.", body = crate::domain::OfficialAutomation),
        (status = 400, description = "`invalid_input`, `unknown_field`, `invalid_cron_expression`, `invalid_timezone`, or `unsupported_beta`; `run_at` cannot be in the past.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; the target references a missing saved agent.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `identity_conflict` on a store identity clash.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract`, `unsupported_tool`, `unsupported_environment`, `unsupported_environment_field`, or `vault_requires_hosted_environment`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false` (checked before body parsing), or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn create_automation(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    // The deployment switch is a gate, not a request rule: a disabled
    // deployment answers `503 automations_disabled` even for a malformed body.
    let registry = registry(&state)?;
    let body = read_object(body.map_err(from_bytes_rejection)?, &headers, false)?;
    let draft = automation_request::automation_create(body)?;
    let automation =
        automations_service::create_automation(registry.automations()?, registry.agents()?, draft)
            .await?;
    Ok((StatusCode::CREATED, Json(automation)).into_response())
}

/// `GET /v1/agents/automations`.
#[utoipa::path(
    get,
    path = "/v1/agents/automations",
    operation_id = "listAutomations",
    tag = "automations",
    params(
        ("after" = Option<String>, Query, description = "Opaque id cursor; an empty string is treated as absent."),
        ("limit" = Option<u32>, Query, description = "Page size 1..=100; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`."),
        ("session_id" = Option<String>, Query, description = "Filter by an `existing_session` target logical id (1..=128 bytes, `[A-Za-z0-9_-]`).")
    ),
    responses(
        (status = 200, description = "One keyset page of automations.", body = crate::http::openapi::registry_schemas::AutomationPage),
        (status = 400, description = "`invalid_query` for duplicate/unknown/out-of-range parameters or an invalid `session_id`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false` (checked before query parsing), or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn list_automations(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let registry = registry(&state)?;
    let window = automation_request::automations_window(&uri)?;
    let page = automations_service::list_automations(registry.automations()?, &window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/automations/{automation_id}`.
#[utoipa::path(
    get,
    path = "/v1/agents/automations/{automation_id}",
    operation_id = "getAutomation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier.")
    ),
    responses(
        (status = 200, description = "Automation.", body = crate::domain::OfficialAutomation),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation`; no automation with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false`, or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn get_automation(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
) -> Result<Response, SwarmError> {
    let automation =
        automations_service::get_automation(registry(&state)?.automations()?, &automation_id)
            .await?;
    Ok(Json(automation).into_response())
}

/// `POST /v1/agents/automations/{automation_id}` (the official update verb).
#[utoipa::path(
    post,
    path = "/v1/agents/automations/{automation_id}",
    operation_id = "updateAutomation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier.")
    ),
    request_body(
        content = Option<crate::http::openapi::registry_schemas::AutomationUpdateRequest>,
        description = "Partial update; empty body is a no-op. `type` is not allowed."
    ),
    responses(
        (status = 200, description = "Updated automation.", body = crate::domain::OfficialAutomation),
        (status = 400, description = "`invalid_input`, `unknown_field`, `invalid_cron_expression`, `invalid_timezone`, or `unsupported_beta`; schedule fields must match the stored automation type.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation` when the automation is missing, or `unknown_agent` when a new target references a missing saved agent.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `automation_state_conflict` when the automation is completed or a concurrent write conflicts.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract`, `unsupported_tool`, `unsupported_environment`, `unsupported_environment_field`, or `vault_requires_hosted_environment`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false` (checked before body parsing), or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn update_automation(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let registry = registry(&state)?;
    let body = read_object(body.map_err(from_bytes_rejection)?, &headers, true)?;
    let update = automation_request::automation_update(body)?;
    let automation = automations_service::update_automation(
        registry.automations()?,
        registry.agents()?,
        &automation_id,
        update,
    )
    .await?;
    Ok(Json(automation).into_response())
}

/// `DELETE /v1/agents/automations/{automation_id}`: `200 AutomationDeleted`.
#[utoipa::path(
    delete,
    path = "/v1/agents/automations/{automation_id}",
    operation_id = "deleteAutomation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier.")
    ),
    responses(
        (status = 200, description = "Automation deleted.", body = crate::domain::AutomationDeleted),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation`; no automation with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false`, or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn delete_automation(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
) -> Result<Response, SwarmError> {
    let deleted =
        automations_service::delete_automation(registry(&state)?.automations()?, &automation_id)
            .await?;
    Ok(Json(deleted).into_response())
}

/// `POST /v1/agents/automations/{automation_id}/pause`.
#[utoipa::path(
    post,
    path = "/v1/agents/automations/{automation_id}/pause",
    operation_id = "pauseAutomation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier.")
    ),
    responses(
        (status = 200, description = "Paused automation. Any request body is ignored.", body = crate::domain::OfficialAutomation),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation`; no automation with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `automation_state_conflict` when the automation cannot be paused.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false`, or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn pause_automation(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
) -> Result<Response, SwarmError> {
    let automation =
        automations_service::pause_automation(registry(&state)?.automations()?, &automation_id)
            .await?;
    Ok(Json(automation).into_response())
}

/// `POST /v1/agents/automations/{automation_id}/resume`.
#[utoipa::path(
    post,
    path = "/v1/agents/automations/{automation_id}/resume",
    operation_id = "resumeAutomation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier.")
    ),
    responses(
        (status = 200, description = "Resumed automation. Any request body is ignored.", body = crate::domain::OfficialAutomation),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, `invalid_cron_expression` / `invalid_timezone` when recomputing the schedule, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation`; no automation with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `automation_state_conflict` when completed or concurrently changed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false`, or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn resume_automation(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
) -> Result<Response, SwarmError> {
    let automation =
        automations_service::resume_automation(registry(&state)?.automations()?, &automation_id)
            .await?;
    Ok(Json(automation).into_response())
}

/// `POST /v1/agents/automations/{automation_id}/invocations`: enqueue a manual
/// delivery; `200` is the queue action, not a created resource (`plan Q8`).
#[utoipa::path(
    post,
    path = "/v1/agents/automations/{automation_id}/invocations",
    operation_id = "triggerAutomationInvocation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier.")
    ),
    responses(
        (status = 200, description = "Manual invocation enqueued (200, not 201). Any request body is ignored.", body = crate::domain::OfficialAutomationInvocation),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation`; no automation with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `identity_conflict` on a store identity clash.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false`, or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn trigger_invocation(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
) -> Result<Response, SwarmError> {
    let invocation = automations_service::create_manual_invocation(
        registry(&state)?.automations()?,
        &automation_id,
    )
    .await?;
    Ok(Json(invocation).into_response())
}

/// `GET /v1/agents/automations/{automation_id}/invocations`.
#[utoipa::path(
    get,
    path = "/v1/agents/automations/{automation_id}/invocations",
    operation_id = "listAutomationInvocations",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier."),
        ("after" = Option<String>, Query, description = "Opaque invocation id cursor; an empty string is treated as absent."),
        ("limit" = Option<u32>, Query, description = "Page size 1..=100; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`.")
    ),
    responses(
        (status = 200, description = "One keyset page of invocation records.", body = crate::http::openapi::registry_schemas::InvocationPage),
        (status = 400, description = "`invalid_query` for duplicate/unknown/out-of-range parameters, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation`; no automation with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false` (checked before query parsing), or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn list_invocations(
    State(state): State<AppState>,
    Path(automation_id): Path<String>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let registry = registry(&state)?;
    let window = automation_request::invocations_window(&uri)?;
    let page =
        automations_service::list_invocations(registry.automations()?, &automation_id, &window)
            .await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/automations/{automation_id}/invocations/{invocation_id}`.
#[utoipa::path(
    get,
    path = "/v1/agents/automations/{automation_id}/invocations/{invocation_id}",
    operation_id = "getAutomationInvocation",
    tag = "automations",
    params(
        ("automation_id" = String, Path, description = "Automation identifier."),
        ("invocation_id" = String, Path, description = "Invocation identifier scoped to the automation.")
    ),
    responses(
        (status = 200, description = "Invocation record.", body = crate::domain::OfficialAutomationInvocation),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_automation_invocation`; no such invocation under this automation.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`automations_disabled` when `PERI_SWARM_AUTOMATIONS_ENABLED=false`, or `registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn get_invocation(
    State(state): State<AppState>,
    Path((automation_id, invocation_id)): Path<(String, String)>,
) -> Result<Response, SwarmError> {
    let invocation = automations_service::get_invocation(
        registry(&state)?.automations()?,
        &automation_id,
        &invocation_id,
    )
    .await?;
    Ok(Json(invocation).into_response())
}
