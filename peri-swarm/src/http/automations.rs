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
