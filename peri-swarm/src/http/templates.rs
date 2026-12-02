//! Environment-template HTTP surface (`/v1/agents/environments/templates`).
//!
//! 模板 CRUD 只返回安全清单；正文由模板服务交给对象存储。

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::error::from_bytes_rejection;
use super::template_request;
use super::AppState;
use crate::domain::SwarmError;
use crate::service::templates as templates_service;

/// `POST /v1/agents/environments/templates`: `201 EnvironmentTemplate`.
pub(crate) async fn create_template(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let body = template_request::read_object(body.map_err(from_bytes_rejection)?, &headers, true)?;
    let (definition, files) = template_request::template_create(body)?;
    let registry = state.registry()?;
    let template = templates_service::create_template(
        registry.templates()?,
        registry.template_objects(),
        definition,
        files.as_ref(),
    )
    .await?;
    Ok((StatusCode::CREATED, Json(template)).into_response())
}

/// `GET /v1/agents/environments/templates`.
pub(crate) async fn list_templates(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = template_request::templates_window(&uri)?;
    let page = templates_service::list_templates(state.registry()?.templates()?, &window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/environments/templates/{environment_template_id}`.
pub(crate) async fn get_template(
    State(state): State<AppState>,
    Path(environment_template_id): Path<String>,
) -> Result<Response, SwarmError> {
    let template =
        templates_service::get_template(state.registry()?.templates()?, &environment_template_id)
            .await?;
    Ok(Json(template).into_response())
}

/// `POST /v1/agents/environments/templates/{environment_template_id}`.
pub(crate) async fn update_template(
    State(state): State<AppState>,
    Path(environment_template_id): Path<String>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let body = template_request::read_object(body.map_err(from_bytes_rejection)?, &headers, true)?;
    let (patch, files) = template_request::template_update(body)?;
    let registry = state.registry()?;
    let template = templates_service::update_template(
        registry.templates()?,
        registry.template_objects(),
        &environment_template_id,
        patch,
        files.as_ref(),
    )
    .await?;
    Ok(Json(template).into_response())
}

/// `DELETE /v1/agents/environments/templates/{environment_template_id}`.
pub(crate) async fn delete_template(
    State(state): State<AppState>,
    Path(environment_template_id): Path<String>,
) -> Result<Response, SwarmError> {
    let registry = state.registry()?;
    let deleted = templates_service::delete_template(
        registry.templates()?,
        registry.template_objects(),
        &environment_template_id,
    )
    .await?;
    Ok(Json(deleted).into_response())
}
