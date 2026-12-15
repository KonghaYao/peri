//! Saved-Agents HTTP surface (`/v1/agents`).
//!
//! Parse, validate, delegate to [`crate::service::agents`], project. The
//! registry is optional in [`AppState`]: without one every route fails closed
//! with `503 registry_unavailable` instead of serving an empty list.

use super::error::Path;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::agent_request;
use super::error::from_bytes_rejection;
use super::AppState;
use crate::domain::{SwarmError, MAX_AGENT_LIMIT};
use crate::service::agents as agents_service;

/// `POST /v1/agents`: `201 Agent`.
#[utoipa::path(
    post,
    path = "/v1/agents",
    operation_id = "createAgent",
    tag = "agents",
    request_body(
        content = crate::http::openapi::registry_schemas::AgentCreateRequest,
        description = "Saved-agent definition; unknown fields are rejected."
    ),
    responses(
        (status = 201, description = "Saved agent created.", body = crate::domain::OfficialAgent),
        (status = 400, description = "`invalid_input`, `unknown_field`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `identity_conflict` on a store identity clash.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn create_agent(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let body = agent_request::read_object(body.map_err(from_bytes_rejection)?, &headers, false)?;
    let definition = agent_request::agent_create(body)?;
    let agent = agents_service::create_agent(state.registry()?.agents()?, definition).await?;
    Ok((StatusCode::CREATED, Json(agent)).into_response())
}

/// `GET /v1/agents`: one id-keyset page (`after`, `limit`, `order`).
#[utoipa::path(
    get,
    path = "/v1/agents",
    operation_id = "listAgents",
    tag = "agents",
    params(
        ("after" = Option<String>, Query, description = "Opaque id cursor; an empty string is treated as absent."),
        ("limit" = Option<u32>, Query, description = "Page size 1..=20; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`.")
    ),
    responses(
        (status = 200, description = "One keyset page of saved agents.", body = crate::http::openapi::registry_schemas::AgentPage),
        (status = 400, description = "`invalid_query` for duplicate/unknown/out-of-range parameters, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn list_agents(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = agent_request::resource_window(&uri, MAX_AGENT_LIMIT)?;
    let page = agents_service::list_agents(state.registry()?.agents()?, &window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/{agent_id}`.
#[utoipa::path(
    get,
    path = "/v1/agents/{agent_id}",
    operation_id = "getAgent",
    tag = "agents",
    params(
        ("agent_id" = String, Path, description = "Saved agent identifier.")
    ),
    responses(
        (status = 200, description = "Saved agent.", body = crate::domain::OfficialAgent),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no saved agent with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn get_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> Result<Response, SwarmError> {
    let agent = agents_service::get_agent(state.registry()?.agents()?, &agent_id).await?;
    Ok(Json(agent).into_response())
}

/// `POST /v1/agents/{agent_id}` (the official update verb).
#[utoipa::path(
    post,
    path = "/v1/agents/{agent_id}",
    operation_id = "updateAgent",
    tag = "agents",
    params(
        ("agent_id" = String, Path, description = "Saved agent identifier.")
    ),
    request_body(
        content = Option<crate::http::openapi::registry_schemas::AgentUpdateRequest>,
        description = "Partial update; empty body is a no-op, omitted fields keep, `null` clears/resets."
    ),
    responses(
        (status = 200, description = "Updated saved agent.", body = crate::domain::OfficialAgent),
        (status = 400, description = "`invalid_input`, `unknown_field`, or `unsupported_beta`; `model` and `experimental` reject `null`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no saved agent with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn update_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let body = agent_request::read_object(body.map_err(from_bytes_rejection)?, &headers, true)?;
    let patch = agent_request::agent_update(body)?;
    let agent = agents_service::update_agent(state.registry()?.agents()?, &agent_id, patch).await?;
    Ok(Json(agent).into_response())
}

/// `DELETE /v1/agents/{agent_id}`: `200 AgentDeleted`.
#[utoipa::path(
    delete,
    path = "/v1/agents/{agent_id}",
    operation_id = "deleteAgent",
    tag = "agents",
    params(
        ("agent_id" = String, Path, description = "Saved agent identifier.")
    ),
    responses(
        (status = 200, description = "Saved agent deleted.", body = crate::domain::AgentDeleted),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no saved agent with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `agent_in_use` when an automation references the agent.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn delete_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> Result<Response, SwarmError> {
    let deleted = agents_service::delete_agent(state.registry()?.agents()?, &agent_id).await?;
    Ok(Json(deleted).into_response())
}
