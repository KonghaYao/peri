//! Environment-template HTTP surface (`/v1/agents/environments/templates`).
//!
//! The template is a declarative registry: CRUD round-trips safe metadata, and
//! the request layer rejects confidential or archive-carrying inputs with
//! `422`. `environments.create` still rejects any `environment_template_id`
//! (`plan §4.3`); this module never applies a template.

use super::error::Path;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::State;
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::error::from_bytes_rejection;
use super::template_request;
use super::AppState;
use crate::domain::SwarmError;
use crate::service::templates as templates_service;

/// `POST /v1/agents/environments/templates`: `201 EnvironmentTemplate`.
#[utoipa::path(
    post,
    path = "/v1/agents/environments/templates",
    operation_id = "createTemplate",
    tag = "templates",
    request_body(
        content = Option<crate::http::openapi::registry_schemas::TemplateCreateRequest>,
        description = "Optional template definition; an empty body stores the defaults. Non-empty `env`, `setup_commands`, `files`, `plugins`, or inline skills return 422."
    ),
    responses(
        (status = 201, description = "Environment template created.", body = crate::domain::OfficialEnvironmentTemplate),
        (status = 400, description = "`invalid_input`, `unknown_field`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header, or `identity_conflict` on a store identity clash.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract` for non-empty `env`, `setup_commands`, `files`, `plugins`, or `inline` skills.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn create_template(
    State(state): State<AppState>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let body = template_request::read_object(body.map_err(from_bytes_rejection)?, &headers, true)?;
    let definition = template_request::template_create(body)?;
    let template =
        templates_service::create_template(state.registry()?.templates()?, definition).await?;
    Ok((StatusCode::CREATED, Json(template)).into_response())
}

/// `GET /v1/agents/environments/templates`.
#[utoipa::path(
    get,
    path = "/v1/agents/environments/templates",
    operation_id = "listTemplates",
    tag = "templates",
    params(
        ("after" = Option<String>, Query, description = "Opaque id cursor; an empty string is treated as absent."),
        ("limit" = Option<u32>, Query, description = "Page size 1..=100; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`.")
    ),
    responses(
        (status = 200, description = "One keyset page of environment templates.", body = crate::http::openapi::registry_schemas::TemplatePage),
        (status = 400, description = "`invalid_query` for duplicate/unknown/out-of-range parameters, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn list_templates(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let window = template_request::templates_window(&uri)?;
    let page = templates_service::list_templates(state.registry()?.templates()?, &window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/environments/templates/{environment_template_id}`.
#[utoipa::path(
    get,
    path = "/v1/agents/environments/templates/{environment_template_id}",
    operation_id = "getTemplate",
    tag = "templates",
    params(
        ("environment_template_id" = String, Path, description = "Environment template identifier.")
    ),
    responses(
        (status = 200, description = "Environment template.", body = crate::domain::OfficialEnvironmentTemplate),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment_template`; no template with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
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
#[utoipa::path(
    post,
    path = "/v1/agents/environments/templates/{environment_template_id}",
    operation_id = "updateTemplate",
    tag = "templates",
    params(
        ("environment_template_id" = String, Path, description = "Environment template identifier.")
    ),
    request_body(
        content = Option<crate::http::openapi::registry_schemas::TemplateUpdateRequest>,
        description = "Partial update; empty body is a no-op, omitted fields keep, and `null` clears/resets."
    ),
    responses(
        (status = 200, description = "Updated environment template.", body = crate::domain::OfficialEnvironmentTemplate),
        (status = 400, description = "`invalid_input`, `unknown_field`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment_template`; no template with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract` for non-empty `env`, `setup_commands`, `files`, `plugins`, or `inline` skills.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn update_template(
    State(state): State<AppState>,
    Path(environment_template_id): Path<String>,
    headers: axum::http::HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let body = template_request::read_object(body.map_err(from_bytes_rejection)?, &headers, true)?;
    let patch = template_request::template_update(body)?;
    let template = templates_service::update_template(
        state.registry()?.templates()?,
        &environment_template_id,
        patch,
    )
    .await?;
    Ok(Json(template).into_response())
}

/// `DELETE /v1/agents/environments/templates/{environment_template_id}`.
#[utoipa::path(
    delete,
    path = "/v1/agents/environments/templates/{environment_template_id}",
    operation_id = "deleteTemplate",
    tag = "templates",
    params(
        ("environment_template_id" = String, Path, description = "Environment template identifier.")
    ),
    responses(
        (status = 200, description = "Environment template deleted.", body = crate::domain::EnvironmentTemplateDeleted),
        (status = 400, description = "`invalid_input` for an invalid resource identifier, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment_template`; no template with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed`; method not supported on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`registry_unavailable` when the registry is not wired or the store fails.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub(crate) async fn delete_template(
    State(state): State<AppState>,
    Path(environment_template_id): Path<String>,
) -> Result<Response, SwarmError> {
    let deleted = templates_service::delete_template(
        state.registry()?.templates()?,
        &environment_template_id,
    )
    .await?;
    Ok(Json(deleted).into_response())
}
