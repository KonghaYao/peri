//! Saved-Agents HTTP surface (`/v1/agents`).
//!
//! Parse, validate, delegate to [`crate::service::agents`], project. The
//! registry is optional in [`AppState`]: without one every route fails closed
//! with `503 registry_unavailable` instead of serving an empty list.

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::agent_request;
use super::error::from_bytes_rejection;
use super::AppState;
use crate::domain::{ErrorCode, ErrorKind, SwarmError, MAX_AGENT_LIMIT};
use crate::service::agents as agents_service;

/// `POST /v1/agents`: `201 Agent`.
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
pub(crate) async fn list_agents(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = agent_request::resource_window(&uri, MAX_AGENT_LIMIT)?;
    let page = agents_service::list_agents(state.registry()?.agents()?, &window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/{agent_id}`.
pub(crate) async fn get_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> Result<Response, SwarmError> {
    let agent = agents_service::get_agent(state.registry()?.agents()?, &agent_id).await?;
    Ok(Json(agent).into_response())
}

/// `POST /v1/agents/{agent_id}` (the official update verb).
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
pub(crate) async fn delete_agent(
    State(state): State<AppState>,
    Path(agent_id): Path<String>,
) -> Result<Response, SwarmError> {
    let deleted = agents_service::delete_agent(state.registry()?.agents()?, &agent_id).await?;
    Ok(Json(deleted).into_response())
}

/// Unsupported method on a registered Agents path: JSON envelope, not an
/// empty-body `405`.
pub(crate) async fn method_not_allowed() -> Result<Response, SwarmError> {
    Err(SwarmError::new(
        ErrorKind::MethodNotAllowed,
        ErrorCode::MethodNotAllowed,
        "method not allowed",
    ))
}
