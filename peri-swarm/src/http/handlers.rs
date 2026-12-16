use super::error::Path;
use axum::body::Bytes;
use axum::extract::rejection::{BytesRejection, JsonRejection, QueryRejection};
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;

use super::error::{from_bytes_rejection, from_json_rejection, from_query_rejection};
use super::request::{
    self, CreateEnvironmentBody, CreateSessionBody, EnvironmentFileCreateBody, EventsQuery,
    ItemsQuery, MetricsQuery, SubagentsQuery, SubmitEventBody, TurnsQuery,
};
use super::{auth, session_vaults, sse, AppState};
use crate::domain::{CreateSessionResponse, LogicalId, SessionDeleted, SwarmError};

/// Process liveness for the bootstrap entry (S6b). Deliberately constant: it
/// does not touch the store, so a green probe means "the gateway is listening",
/// not "the upstream deployment works".
#[utoipa::path(
    get,
    path = "/healthz",
    operation_id = "health",
    tag = "health",
    security(),
    responses(
        (status = 200, description = "Listener is alive; does not touch the store.", body = crate::http::openapi::HealthResponse),
        (status = 405, description = "Unsupported methods on /healthz are answered by axum's default empty-body 405 response outside the guarded router.")
    )
)]
pub async fn healthz() -> (StatusCode, Json<serde_json::Value>) {
    (StatusCode::OK, Json(serde_json::json!({ "status": "ok" })))
}

/// Official `environments.create`: `201 EnvironmentInfo`.
///
/// Creation is lazy: it reserves the identity and workspace partition but does
/// not start the sandbox. The request is wrapped in `environment`; the response
/// is the environment object itself. Unsupported fields are refused by the
/// resolver before any bridge reservation.
#[utoipa::path(
    post,
    path = "/v1/agents/environments",
    operation_id = "createEnvironment",
    tag = "environments",
    request_body(
        content = crate::http::openapi::CreateEnvironmentRequest,
        description = "Wrapped environment create body; only `openai_hosted` is implemented and optional collections must be empty."
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 201, description = "Environment reserved (`EnvironmentInfo`).", body = crate::domain::OfficialEnvironment),
        (status = 400, description = "`invalid_request`, `unknown_field`, `invalid_content_type`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; JSON body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_environment` or `unsupported_environment_field` for populated unsupported fields.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable`; sandbox bridge call failed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`sandbox_bridge_unavailable` when no sandbox bridge is configured, or bridge temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn create_environment(
    State(state): State<AppState>,
    body: Result<Json<CreateEnvironmentBody>, JsonRejection>,
) -> Result<Response, SwarmError> {
    let Json(body) = body.map_err(from_json_rejection)?;
    request::resolve_create_environment(body)?;
    let environment = state.service().create_environment().await?;
    // Official `environments.create` returns the `EnvironmentInfo` object
    // itself; the request is the wrapped side.
    Ok((StatusCode::CREATED, Json(environment)).into_response())
}

/// Official `environments.retrieve`: `200 EnvironmentInfo`.
#[utoipa::path(
    get,
    path = "/v1/agents/environments/{environment_id}",
    operation_id = "getEnvironment",
    tag = "environments",
    params(
        ("environment_id" = String, Path, description = "Logical environment identifier.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Environment projection; a bound environment without a reachable sandbox is returned with `status: failed` and `error.code: sandbox_not_found`.", body = crate::domain::OfficialEnvironment),
        (status = 400, description = "`invalid_input` or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment`; no environment with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable`; sandbox bridge call failed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`sandbox_bridge_unavailable` when no sandbox bridge is configured.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_environment(
    State(state): State<AppState>,
    Path(environment_id): Path<String>,
) -> Result<Response, SwarmError> {
    let environment = state.service().get_environment(&environment_id).await?;
    Ok(Json(environment).into_response())
}

/// Peri 扩展：停止未被引用的环境，保留工作区数据。
#[utoipa::path(
    delete,
    path = "/v1/agents/environments/{environment_id}",
    operation_id = "deleteEnvironment",
    tag = "environments",
    description = "Peri extension: stops an unreferenced environment while keeping workspace data.",
    params(
        ("environment_id" = String, Path, description = "Logical environment identifier.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Environment stopped and marked deleted.", body = crate::http::openapi::EnvironmentDeleted),
        (status = 400, description = "`invalid_input` or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment`; no environment with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`environment_in_use` when a session still references it, or `unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable`; sandbox bridge call failed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`sandbox_bridge_unavailable` when no sandbox bridge is configured.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn delete_environment(
    State(state): State<AppState>,
    Path(environment_id): Path<String>,
) -> Result<Response, SwarmError> {
    state.service().delete_environment(&environment_id).await?;
    Ok(Json(serde_json::json!({
        "id": environment_id,
        "object": "agent.environment.deleted",
        "deleted": true,
    }))
    .into_response())
}

/// Official `environments.list`: one bounded id-keyset page.
#[utoipa::path(
    get,
    path = "/v1/agents/environments",
    operation_id = "listEnvironments",
    tag = "environments",
    params(
        ("after" = Option<String>, Query, description = "Exclusive environment-id cursor; control characters are rejected."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "Page size 1..=100; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`."),
        ("type" = Option<String>, Query, description = "Hosting filter; only `openai_hosted` is accepted.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "One page of environments.", body = crate::domain::EnvironmentPage),
        (status = 400, description = "`invalid_query`, `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_environment` for an unsupported `type` filter.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable`; sandbox bridge call failed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`sandbox_bridge_unavailable` when no sandbox bridge is configured.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_environments(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let query = request::query_fields(&uri)?;
    let window = request::resolve_environments_window(&query)?;
    let page = state.service().list_environments(window).await?;
    Ok(Json(page).into_response())
}

/// Official `environments.files.create`: copy inline bytes into the workspace.
///
/// The two official variants are `inline` and `file_id`; only `inline` is
/// implemented, and `file_id` is refused by the resolver with a `422`
/// (`files_api_unavailable`) before the bridge is contacted.
#[utoipa::path(
    post,
    path = "/v1/agents/environments/{environment_id}/files",
    operation_id = "createEnvironmentFile",
    tag = "environments",
    params(
        ("environment_id" = String, Path, description = "Logical environment identifier.")
    ),
    request_body(
        content = crate::http::openapi::EnvironmentFileCreateRequest,
        description = "Inline file upload; `type: file_id` is recognized and refused with 422."
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "File written into the environment workspace.", body = crate::domain::OfficialEnvironmentFile),
        (status = 400, description = "`invalid_request` (path/type/base64), `invalid_content_type`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment`; no environment with this id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; decoded payload exceeds 4 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; JSON body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract`; `type: file_id` is not implemented.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable`; sandbox bridge call failed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`sandbox_bridge_unavailable` when no sandbox bridge is configured.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn create_environment_file(
    State(state): State<AppState>,
    Path(environment_id): Path<String>,
    body: Result<Json<EnvironmentFileCreateBody>, JsonRejection>,
) -> Result<Response, SwarmError> {
    let Json(body) = body.map_err(from_json_rejection)?;
    let request = request::resolve_environment_file_create(body)?;
    let file = state
        .service()
        .create_environment_file(&environment_id, request)
        .await?;
    Ok(Json(file).into_response())
}

/// Official `environments.files.list`: one `TokenPage` of live files.
#[utoipa::path(
    get,
    path = "/v1/agents/environments/{environment_id}/files",
    operation_id = "listEnvironmentFiles",
    tag = "environments",
    params(
        ("environment_id" = String, Path, description = "Logical environment identifier."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "Page size 1..=100; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`."),
        ("path" = Option<String>, Query, description = "Absolute logical workspace directory; `/workspace` is allowed."),
        ("page" = Option<String>, Query, description = "Opaque cursor echoed from `next`.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "One `TokenPage` of live files.", body = crate::domain::EnvironmentFilePage),
        (status = 400, description = "`invalid_query`, `invalid_request` for an invalid path, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_environment`; no environment with this id, or its sandbox was not found.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; directory scan budget exceeded.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable`; sandbox bridge call failed.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`sandbox_bridge_unavailable` when no sandbox bridge is configured.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_environment_files(
    State(state): State<AppState>,
    Path(environment_id): Path<String>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let query = request::query_fields(&uri)?;
    let window = request::resolve_environment_files_window(&query)?;
    let page = state
        .service()
        .list_environment_files(&environment_id, window)
        .await?;
    Ok(Json(page).into_response())
}

#[utoipa::path(
    post,
    path = "/v1/agents/sessions",
    operation_id = "createSession",
    tag = "sessions",
    description = "Creates or attaches a public session. Non-stream create answers 201 when created and 200 when attached; `stream: true` answers a `text/event-stream` response whose initial frames are `agent.session.created` (new sessions only) followed by `session`.",
    params(
        ("Idempotency-Key" = Option<String>, Header, description = "At most one ASCII value; derives a stable `logicalId` when the body omits it.")
    ),
    request_body(
        content = crate::http::openapi::CreateSessionRequest,
        description = "Session create parameters; unknown fields are rejected."
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 201, description = "Non-stream create: new session created.", body = crate::domain::CreateSessionResponse),
        (status = 200, description = "Non-stream attach of an existing session (`created: false`), or SSE stream when `stream: true`.", content(
            (crate::domain::CreateSessionResponse = "application/json"),
            ("text/event-stream", item_schema = crate::http::openapi::SseFrame)
        )),
        (status = 400, description = "`invalid_input`, `invalid_request`, `invalid_logical_id`, `unknown_field`, `empty_input`, `invalid_query`, `unsupported_beta` (Vault envelope for vault intent), `cwd_not_found`, `cwd_not_normalizable`, `model_not_supported`, or `invalid_content_type`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for `x-peri-swarm-expect`, or `identity_conflict` when an attach conflicts with the stored session.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; JSON body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract`, `unsupported_tool`, `unsupported_environment`, `unsupported_environment_field`, `vault_network_unsupported`, or `vault_requires_hosted_environment`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable` when workspace resolution or execution setup fails.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`upstream_unavailable` (`open_subscription`, e.g. subscription budget exhausted), `queue_unavailable`, or store unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn create_session(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Json<CreateSessionBody>, JsonRejection>,
) -> Result<Response, SwarmError> {
    let Json(body) = body.map_err(from_json_rejection)?;
    let vault_intent = session_vaults::has_create_intent(&body);
    if vault_intent {
        if let Err(error) = auth::require_agents_beta(&headers) {
            return Ok(error.into_response());
        }
    }
    let (command, stream) =
        request::resolve_create(body, &headers, state.config().workspace_root()).await?;
    if let Some(options) = stream {
        // Subscribe before acceptance. The executor owns all work after
        // handoff, even if the HTTP response is never polled.
        let subscription = state.service().open_stream(&command.logical_id).await?;
        let result = state.service().create_session(command).await?;
        return Ok(sse::create_response(
            &result,
            subscription,
            state.config().sse_heartbeat,
            options,
        ));
    }

    let result = state.service().create_session(command).await?;
    let status = if result.created {
        StatusCode::CREATED
    } else {
        StatusCode::OK
    };
    let response = CreateSessionResponse::new(result.session, result.created);
    Ok((status, Json(response)).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}",
    operation_id = "getSession",
    tag = "sessions",
    description = "Retrieves one session projection, refreshing sandbox observation on a best-effort basis.",
    params(
        ("logical_id" = String, Path, description = "Public session identity matching `^[A-Za-z0-9_-]{1,128}$`.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Current session projection, including best-effort sandbox state.", body = crate::domain::SessionView),
        (status = 400, description = "`invalid_logical_id` or `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_session(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let session = state.service().retrieve_session(&logical_id).await?;
    Ok(Json(session).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions",
    operation_id = "listSessions",
    tag = "sessions",
    description = "Lists sessions with id-keyset pagination; list entries always project `usage: null`.",
    params(
        ("after" = Option<String>, Query, description = "Exclusive logical-id cursor; control characters return `400 invalid_query`."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 500, description = "Page size 1..=500; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`."),
        ("agent_id" = Option<String>, Query, description = "Exact saved-agent selector filter (`root` matches inline/legacy sessions)."),
        ("metadata[<key>]" = Option<String>, Query, description = "Repeatable exact metadata filter; at most 16 pairs, key 1..=64 chars, value <=512 chars, no NUL.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "One keyset page of sessions; `usage` is always `null` in list entries.", body = crate::http::openapi::SessionPage),
        (status = 400, description = "`invalid_query` for duplicate/unknown/out-of-range parameters, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_sessions(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, SwarmError> {
    let query = request::query_fields(&uri)?;
    let window = request::resolve_sessions_window(&query)?;
    let page = state.service().list_sessions(window).await?;
    Ok(Json(page).into_response())
}

/// `GET /v1/agents/metrics`: per-session token usage over one bounded window.
#[utoipa::path(
    get,
    path = "/v1/agents/metrics",
    operation_id = "getAgentMetrics",
    tag = "sessions",
    params(
        ("start_time" = Option<i64>, Query, description = "Window start in Unix microseconds; defaults to `end_time - 24h`. Must not exceed `end_time`; window span max 31 days."),
        ("end_time" = Option<i64>, Query, description = "Window end in Unix microseconds; defaults to now."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 500, description = "Maximum sessions returned; defaults to 50.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Per-session token usage and window totals.", body = crate::domain::AgentMetrics),
        (status = 400, description = "`invalid_query` for invalid window bounds, span, limit, or unknown parameters, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_agent_metrics(
    State(state): State<AppState>,
    query: Result<Query<MetricsQuery>, QueryRejection>,
) -> Result<Response, SwarmError> {
    let Query(query) = query.map_err(from_query_rejection)?;
    // The resolver owns the window rule; the default window ends now.
    let now_us = crate::domain::official::unix_now().saturating_mul(1_000_000);
    let window = request::resolve_metrics_window(&query, now_us)?;
    let metrics = state.service().agent_metrics(window).await?;
    Ok(Json(metrics).into_response())
}

#[utoipa::path(
    post,
    path = "/v1/agents/sessions/{logical_id}",
    operation_id = "updateSession",
    tag = "sessions",
    description = "Updates model, tools, metadata, prompt cache options or vault mounts. An empty body, `null`, or `{}` is a read-only no-op returning the current projection.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("OpenAI-Beta" = Option<String>, Header, description = "Required as `agents=v1` when `vault_ids` is present in the body (Vault error projection on failure).")
    ),
    request_body(
        content = Option<crate::http::openapi::UpdateSessionRequest>,
        description = "Partial update; omitted fields keep, `null` clears, values replace."
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Updated session projection, or the current projection for an empty update.", body = crate::domain::SessionView),
        (status = 400, description = "`invalid_request`, `unknown_field`, `invalid_content_type`, `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`, `turn_in_progress`, or `session_conflict`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; non-empty body requires a JSON content type.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_contract` (frozen instructions, reasoning/service_tier policy, or unsupported tool/environment field).", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`session_resume_required` when no live host exists but a persisted turn is still open.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn update_session(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let bytes = body.map_err(from_bytes_rejection)?;
    let Some(body) = request::parse_update_body(&bytes, &headers)? else {
        // The official SDK sends no body and no content-type for
        // `update(id)` / `update(id, null)`. An empty update has nothing to
        // apply, so answer with the current projection and write nothing
        // (design §4.1) instead of running the in-flight admission.
        let session = state.service().get_session(&logical_id).await?;
        return Ok(Json(session).into_response());
    };
    let vault_intent = !body.vault_ids.is_keep();
    if vault_intent {
        if let Err(error) = auth::require_agents_beta(&headers) {
            return Ok(error.into_response());
        }
    }
    let command = request::resolve_update(body)?;
    let session = state.service().update_session(&logical_id, command).await?;
    Ok(Json(session).into_response())
}

#[utoipa::path(
    delete,
    path = "/v1/agents/sessions/{logical_id}",
    operation_id = "deleteSession",
    tag = "sessions",
    description = "Deletes a session; refuses while a turn is live or when recovery is required.",
    params(
        ("logical_id" = String, Path, description = "Public session identity.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Session deleted.", body = crate::domain::SessionDeleted),
        (status = 400, description = "`invalid_logical_id` or `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`, or the session has a live turn.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`session_resume_required` when no live host exists but a persisted turn is still open.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn delete_session(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    state.service().delete_session(&logical_id).await?;
    Ok(Json(SessionDeleted::new(logical_id.as_str())).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}/turns",
    operation_id = "listSessionTurns",
    tag = "sessions",
    description = "Lists turns for this session with cursor pagination.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("after" = Option<String>, Query, description = "Exclusive turn-id cursor; control characters are rejected."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 500, description = "Page size 1..=500; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "One page of turns.", body = crate::http::openapi::TurnPage),
        (status = 400, description = "`invalid_logical_id`, `invalid_query`, or `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_turns(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
    query: Result<Query<TurnsQuery>, QueryRejection>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let Query(query) = query.map_err(from_query_rejection)?;
    let window = request::resolve_turns_window(&query)?;
    let page = state.service().list_turns(&logical_id, window).await?;
    Ok(Json(page).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}/turns/{turn_id}",
    operation_id = "getSessionTurn",
    tag = "sessions",
    description = "Retrieves one turn snapshot for this session.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("turn_id" = String, Path, description = "Turn identifier (`turn_input_<inputId>` or `turn_<itemId>`).")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Turn snapshot.", body = crate::domain::OfficialTurn),
        (status = 400, description = "`invalid_logical_id`, `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent` or unknown turn.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_turn(
    State(state): State<AppState>,
    Path((logical_id, turn_id)): Path<(String, String)>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let turn = state.service().get_turn(&logical_id, &turn_id).await?;
    Ok(Json(turn).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}/subagents",
    operation_id = "listSessionSubagents",
    tag = "sessions",
    description = "Lists subagents derived from the Peri session tree for this session.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("after" = Option<String>, Query, description = "Exclusive subagent-id cursor; control characters are rejected."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 500, description = "Page size 1..=500; defaults to 20."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "One page of subagents.", body = crate::http::openapi::SubagentPage),
        (status = 400, description = "`invalid_logical_id`, `invalid_query`, or `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_subagents(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
    query: Result<Query<SubagentsQuery>, QueryRejection>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let Query(query) = query.map_err(from_query_rejection)?;
    let window = request::resolve_subagents_window(&query)?;
    let page = state.service().list_subagents(&logical_id, window).await?;
    Ok(Json(page).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}/subagents/{subagent_id}",
    operation_id = "getSessionSubagent",
    tag = "sessions",
    description = "Retrieves one subagent projection for this session.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("subagent_id" = String, Path, description = "Subagent (child thread) identifier.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "Subagent snapshot.", body = crate::domain::OfficialSubagent),
        (status = 400, description = "`invalid_logical_id`, `invalid_input`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent` or unknown subagent.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_subagent(
    State(state): State<AppState>,
    Path((logical_id, subagent_id)): Path<(String, String)>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let subagent = state
        .service()
        .get_subagent(&logical_id, &subagent_id)
        .await?;
    Ok(Json(subagent).into_response())
}

/// Registered official resource the gateway cannot map.
///
/// Registering the route (instead of letting axum answer) keeps the error a
/// gateway JSON envelope and still runs the Bearer gate.
pub async fn unsupported_resource(uri: Uri) -> Result<Response, SwarmError> {
    Err(SwarmError::unsupported_resource(official_resource(
        uri.path(),
    )))
}

fn official_resource(path: &str) -> &'static str {
    let subagent_turns =
        path.contains("/subagents/") && (path.contains("/turns/") || path.ends_with("/turns"));
    if path.contains("/traces") {
        "sessions.traces"
    } else if path.contains("/artifacts") && path.ends_with("/content") {
        "sessions.artifacts.content"
    } else if path.contains("/artifacts") {
        "sessions.artifacts"
    } else if subagent_turns && path.ends_with("/items") {
        "sessions.subagents.turns.items"
    } else if subagent_turns {
        "sessions.subagents.turns"
    } else if path.contains("/subagents/") && path.ends_with("/items") {
        "sessions.subagents.items"
    } else if path.contains("/subagents") {
        "sessions.subagents"
    } else if path.contains("/turns/") && path.ends_with("/items") {
        "sessions.turns.items"
    } else {
        "unknown"
    }
}

#[utoipa::path(
    post,
    path = "/v1/agents/sessions/{logical_id}/events",
    operation_id = "submitSessionEvent",
    tag = "sessions",
    description = "Submits one native input or official envelope event; answers 202 with an acceptance outcome or approval/elicitation receipt.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("Idempotency-Key" = Option<String>, Header, description = "At most one ASCII value; used to derive `inputId` when omitted.")
    ),
    request_body(
        content = crate::http::openapi::SubmitEventRequest,
        description = "Native input submission or an official single-event envelope (message, cancel, MCP approval result, or elicitation result)."
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 202, description = "Input accepted (`InputOutcome`) or approval/elicitation settled (`ApprovalReceipt`).", body = crate::http::openapi::SubmitEventResponse),
        (status = 400, description = "`invalid_input`, `empty_input`, `invalid_content_type`, `unsupported_beta` (Vault envelope for vault intent), or `unknown_field`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`, or `unknown_required_action` with `{requestId}`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`, `input_conflict`, `required_action_settled`, or `session_conflict`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`request_too_large`; request body exceeds 8 MiB or a field exceeds its limit.", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`invalid_content_type`; JSON body requires `Content-Type: application/json`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 502, description = "`upstream_unavailable` when approval delivery to the host fails, or `session_resume_required` (details.operation = `session_resume_required`) when a cancel event is submitted without a live host while a persisted unfinished turn still requires resume.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`queue_unavailable`, `required_action_settlement_failed`, or store unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn submit_event(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<String>,
    body: Result<Json<SubmitEventBody>, JsonRejection>,
) -> Result<Response, SwarmError> {
    let Json(body) = body.map_err(from_json_rejection)?;
    let logical_id = LogicalId::parse(&logical_id)?;
    let submission = match request::resolve_event(&logical_id, body, &headers)? {
        request::SubmitEvent::Input(submission) => submission,
        request::SubmitEvent::Approval(answer) => {
            // The answer goes back to the still-suspended `_peri/turn`; it
            // never creates or queues a turn.
            let receipt = state
                .service()
                .respond_required_action(
                    &logical_id,
                    &answer.request_id,
                    answer.decision,
                    answer.input_id,
                )
                .await?;
            return Ok((StatusCode::ACCEPTED, Json(receipt)).into_response());
        }
    };
    // `202` is acceptance, not durable completion: the response is sent once the
    // receipt, user item, turn reservation and handoff are persisted. The turn
    // itself is owned by the session executor, so this handler never spawns it
    // and a dropped response future cannot strand an accepted input.
    let outcome = state
        .service()
        .accept_input(&logical_id, submission)
        .await?;
    Ok((StatusCode::ACCEPTED, Json(outcome)).into_response())
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}/events",
    operation_id = "streamSessionEvents",
    tag = "sessions",
    description = "Streams persisted backlog (when a cursor is given) followed by live events as SSE. `SseFrame` is an open union of typed branches (`item`, `turn`, `gap`, `heartbeat`, `session`, the 16 official event names) plus a raw passthrough fallback; clients dispatch by `event` first, then parse/validate `data`, and fall back to raw on unknown events or decoding failures. Persisted `item` frames carry an SSE `id` equal to `seq`; raw passthrough frames may also preserve the original SSE `id` even when reusing a known event name.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("afterSeq" = Option<u64>, Query, description = "Resume cursor; must match `after`/`Last-Event-ID` when both are supplied."),
        ("after" = Option<u64>, Query, description = "Alias of `afterSeq`."),
        ("include_obfuscation" = Option<bool>, Query, description = "Add connection-local `obfuscation` padding to official frames; defaults to true."),
        ("Last-Event-ID" = Option<String>, Header, description = "Repeatable legacy cursor; each value must be a decimal u64 matching the query cursor.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "SSE stream; `cache-control: no-cache` and `x-accel-buffering: no`.", content_type = "text/event-stream", item_schema = crate::http::openapi::SseFrame),
        (status = 400, description = "`invalid_query`, `conflicting_cursor`, `invalid_logical_id`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn stream_events(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(logical_id): Path<String>,
    query: Result<Query<EventsQuery>, QueryRejection>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let Query(query) = query.map_err(from_query_rejection)?;
    let cursor = request::resolve_events_cursor(&query, &headers)?;
    let subscription = state.service().subscribe(&logical_id, cursor).await?;
    Ok(sse::event_response(
        subscription,
        state.config().sse_heartbeat,
        request::StreamOptions::new(query.include_obfuscation),
    ))
}

#[utoipa::path(
    get,
    path = "/v1/agents/sessions/{logical_id}/items",
    operation_id = "listSessionItems",
    tag = "sessions",
    description = "Lists one page of persisted item rows plus official item projections.",
    params(
        ("logical_id" = String, Path, description = "Public session identity."),
        ("afterSeq" = Option<u64>, Query, description = "Decimal sequence cursor; must agree with numeric `after`."),
        ("after" = Option<String>, Query, description = "Decimal seq or `itim_...` item id cursor."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 500, description = "Page size 1..=500; defaults to 200."),
        ("order" = Option<String>, Query, description = "`asc` or `desc`; defaults to `desc`.")
    ),
    responses(
        (status = 405, description = "`method_not_allowed`; unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 200, description = "One page of raw item rows plus official item projections.", body = crate::http::openapi::ItemPage),
        (status = 400, description = "`invalid_query`, `conflicting_cursor`, `invalid_logical_id`, or `unsupported_beta`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; missing or invalid deployment Bearer key.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_agent`; no session with this logical id.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` for an invalid `x-peri-swarm-expect` header.", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`items_scan_limit` when the page scan budget is exhausted.", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "Store or service temporarily unavailable.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_items(
    State(state): State<AppState>,
    Path(logical_id): Path<String>,
    query: Result<Query<ItemsQuery>, QueryRejection>,
) -> Result<Response, SwarmError> {
    let logical_id = LogicalId::parse(&logical_id)?;
    let Query(query) = query.map_err(from_query_rejection)?;
    let window = request::resolve_items_window(&query)?;
    let page = state.service().list_items(&logical_id, window).await?;
    Ok(Json(page).into_response())
}
