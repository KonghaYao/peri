//! OpenAI 兼容 Vault / credential REST 表面（设计稿 §1）。
//!
//! 十个操作全部注册在既有 `auth::guard` 保护的 router 内。响应只由公共投影
//! （[`crate::vaults::model::Vault`] / [`VaultCredential`]）序列化；成功写响应同样
//! 如此。这里没有读取密文、nonce 或内部 revision 的路径。

use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Serialize;

use super::error::{from_vault_body_rejection, VaultApiError};
use super::vault_request;
use super::AppState;
use crate::vaults::model::{CredentialPatch, Vault, VaultCredential};
use crate::vaults::VaultService;

/// Vault REST 写体上限（设计稿 §6：256 KiB）。由路由子树的
/// `DefaultBodyLimit` 在分配前执行；不写磁盘、不 spool。
pub(crate) const MAX_BODY_BYTES: usize = 256 * 1024;

/// 请求目标（path + query）上限（设计稿 §6：16 KiB）。
pub(crate) const MAX_REQUEST_TARGET_BYTES: usize = 16 * 1024;

/// 只有 `/v1/vaults` 及其子路径使用 Vault 门禁、信封与缓存头。
pub(crate) fn is_vault_path(path: &str) -> bool {
    path == "/v1/vaults" || path.starts_with("/v1/vaults/")
}

fn vaults(state: &AppState) -> Result<&VaultService, VaultApiError> {
    state
        .vaults()
        .map(AsRef::as_ref)
        .ok_or_else(|| VaultApiError::from_vault(crate::vaults::VaultError::Disabled))
}

/// `{object:"list",data,first_id,last_id,has_more}`；空页两个 ID 均为 null。
#[derive(Serialize)]
struct ListPage<T> {
    object: &'static str,
    data: Vec<T>,
    first_id: Option<String>,
    last_id: Option<String>,
    has_more: bool,
}

fn page<T>(rows: Vec<T>, limit: u32, id: impl Fn(&T) -> String) -> ListPage<T> {
    let mut rows = rows;
    let has_more = rows.len() > limit as usize;
    rows.truncate(limit as usize);
    let first_id = rows.first().map(&id);
    let last_id = rows.last().map(id);
    ListPage {
        object: "list",
        data: rows,
        first_id,
        last_id,
        has_more,
    }
}

/// 已注册路径的未支持方法：固定 405 信封，而不是 axum 的空 body。
pub(crate) async fn method_not_allowed() -> Result<Response, VaultApiError> {
    Err(VaultApiError::method_not_allowed())
}

/// `POST /v1/vaults`：空 body 或 `{name?,metadata?}` → `201 Vault`。
#[utoipa::path(
    post,
    path = "/v1/vaults",
    operation_id = "createVault",
    tag = "vaults",
    description = "Creates a vault; an empty body is allowed. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    request_body(
        content = Option<crate::http::openapi::vault_schemas::VaultCreateRequest>,
        content_type = "application/json",
        description = "Empty body is treated as `{}`; a present body must be a JSON object (JSON `null` is rejected)."
    ),
    responses(
        (status = 201, description = "Vault created.", body = Vault),
        (status = 400, description = "`unsupported_beta`, `invalid_input`, or `unknown_field` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`, `identity_conflict`, or `vault_quota_exceeded`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`body_too_large` (request body exceeds 256 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type` (non-empty body without `Content-Type: application/json`).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn create_vault(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, VaultApiError> {
    let body =
        vault_request::read_object(body.map_err(from_vault_body_rejection)?, &headers, true)?;
    let input = vault_request::vault_create(body)?;
    let vault = vaults(&state)?
        .create_vault(input.name, input.metadata)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok((StatusCode::CREATED, Json(vault)).into_response())
}

/// `GET /v1/vaults`：ID 游标分页。
#[utoipa::path(
    get,
    path = "/v1/vaults",
    operation_id = "listVaults",
    tag = "vaults",
    description = "Lists vaults with ID-cursor pagination. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("after" = Option<String>, Query, description = "Opaque cursor: `vault_<canonical UUIDv7>`; empty is ignored and malformed values return `400 invalid_query`."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "Page size (default 20, range 1..=100); invalid values return `400 invalid_query`."),
        ("order" = Option<String>, Query, description = "Sort order: `asc` or `desc` (default `desc`)."),
        ("status" = Option<String>, Query, description = "Filter status: `active` or `archived`; cannot be combined with `status[]`."),
        ("status[]" = Option<Vec<String>>, Query, description = "Repeated status filter (`active` or `archived`); duplicates or mixing with scalar `status` return `400 invalid_query`."),
        ("metadata[<key>]" = Option<String>, Query, description = "Repeatable metadata filter (`metadata[<key>]=value`); at most 16 pairs, key 1..=64 chars without `[`/`]`, value <=512 chars, no NUL. Unknown query keys return `400 invalid_query`.")
    ),
    responses(
        (status = 200, description = "Vault page.", body = crate::http::openapi::vault_schemas::VaultPage),
        (status = 400, description = "`unsupported_beta` or `invalid_query` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_vaults(
    State(state): State<AppState>,
    uri: Uri,
) -> Result<Response, VaultApiError> {
    let window = vault_request::vault_window(&uri)?;
    let rows = vaults(&state)?
        .list_vaults(&window)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(page(rows, window.limit, |row: &Vault| row.id.clone())).into_response())
}

/// `GET /v1/vaults/{vault_id}`。
#[utoipa::path(
    get,
    path = "/v1/vaults/{vault_id}",
    operation_id = "getVault",
    tag = "vaults",
    description = "Retrieves a vault by id. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`.")
    ),
    responses(
        (status = 200, description = "Vault.", body = Vault),
        (status = 400, description = "`unsupported_beta` or `invalid_input` for a malformed `vault_id` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_vault(
    State(state): State<AppState>,
    Path(vault_id): Path<String>,
) -> Result<Response, VaultApiError> {
    let vault = vaults(&state)?
        .get_vault(&vault_id)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(vault).into_response())
}

/// `POST /v1/vaults/{vault_id}`：更新 name/metadata；空 body 为 no-op。
#[utoipa::path(
    post,
    path = "/v1/vaults/{vault_id}",
    operation_id = "updateVault",
    tag = "vaults",
    description = "Updates vault name and/or metadata; an empty body is a no-op. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`.")
    ),
    request_body(
        content = Option<crate::http::openapi::vault_schemas::VaultUpdateRequest>,
        content_type = "application/json",
        description = "Empty body is a no-op; a present body must be a JSON object with only `name` and `metadata`."
    ),
    responses(
        (status = 200, description = "Updated vault.", body = Vault),
        (status = 400, description = "`unsupported_beta`, `invalid_input`, or `unknown_field` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`body_too_large` (request body exceeds 256 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type` (non-empty body without `Content-Type: application/json`).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn update_vault(
    State(state): State<AppState>,
    Path(vault_id): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, VaultApiError> {
    let body =
        vault_request::read_object(body.map_err(from_vault_body_rejection)?, &headers, true)?;
    let patch = vault_request::vault_update(body)?;
    let vault = vaults(&state)?
        .update_vault(&vault_id, patch)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(vault).into_response())
}

/// `DELETE /v1/vaults/{vault_id}`：级联删除全部 credential。
#[utoipa::path(
    delete,
    path = "/v1/vaults/{vault_id}",
    operation_id = "deleteVault",
    tag = "vaults",
    description = "Deletes a vault and cascades to its credentials. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`.")
    ),
    responses(
        (status = 200, description = "Vault deleted.", body = crate::http::openapi::vault_schemas::VaultDeleted),
        (status = 400, description = "`unsupported_beta` or `invalid_input` for a malformed `vault_id` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn delete_vault(
    State(state): State<AppState>,
    Path(vault_id): Path<String>,
) -> Result<Response, VaultApiError> {
    vaults(&state)?
        .delete_vault(&vault_id)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(serde_json::json!({
        "id": vault_id,
        "deleted": true,
        "object": "vault.deleted",
    }))
    .into_response())
}

/// `POST /v1/vaults/{vault_id}/credentials`：secret 只写。
#[utoipa::path(
    post,
    path = "/v1/vaults/{vault_id}/credentials",
    operation_id = "createCredential",
    tag = "vaults",
    description = "Creates a write-only credential under a vault. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`.")
    ),
    request_body(
        content = crate::http::openapi::vault_schemas::CredentialCreateRequest,
        content_type = "application/json",
        description = "An empty body is rejected with `400 invalid_input`."
    ),
    responses(
        (status = 201, description = "Credential created (secret value never returned).", body = VaultCredential),
        (status = 400, description = "`unsupported_beta`, `invalid_input`, or `unknown_field` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`, `identity_conflict`, or `vault_quota_exceeded`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`body_too_large` (request body exceeds 256 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type` (non-empty body without `Content-Type: application/json`).", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_credential_auth` (`auth.type` is `static_bearer` or `mcp_oauth`).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn create_credential(
    State(state): State<AppState>,
    Path(vault_id): Path<String>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, VaultApiError> {
    let body =
        vault_request::read_object(body.map_err(from_vault_body_rejection)?, &headers, false)?;
    let input = vault_request::credential_create(body)?;
    let credential = vaults(&state)?
        .create_credential(&vault_id, input.name, input.metadata, input.auth)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok((StatusCode::CREATED, Json(credential)).into_response())
}

/// `GET /v1/vaults/{vault_id}/credentials`：不返回 secret。
#[utoipa::path(
    get,
    path = "/v1/vaults/{vault_id}/credentials",
    operation_id = "listCredentials",
    tag = "vaults",
    description = "Lists credentials under a vault with ID-cursor pagination (secret values never returned). Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`."),
        ("after" = Option<String>, Query, description = "Opaque cursor: `cred_<canonical UUIDv7>`; empty is ignored and malformed values return `400 invalid_query`."),
        ("limit" = Option<u32>, Query, minimum = 1, maximum = 100, description = "Page size (default 20, range 1..=100); invalid values return `400 invalid_query`."),
        ("order" = Option<String>, Query, description = "Sort order: `asc` or `desc` (default `desc`)."),
        ("status" = Option<String>, Query, description = "Filter status: `active` or `archived`; cannot be combined with `status[]`."),
        ("status[]" = Option<Vec<String>>, Query, description = "Repeated status filter (`active` or `archived`); duplicates or mixing with scalar `status` return `400 invalid_query`."),
        ("metadata[<key>]" = Option<String>, Query, description = "Repeatable metadata filter (`metadata[<key>]=value`); at most 16 pairs, key 1..=64 chars without `[`/`]`, value <=512 chars, no NUL. Unknown query keys return `400 invalid_query`.")
    ),
    responses(
        (status = 200, description = "Credential page (secret values never returned).", body = crate::http::openapi::vault_schemas::CredentialPage),
        (status = 400, description = "`unsupported_beta`, `invalid_input` for a malformed `vault_id`, or `invalid_query` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn list_credentials(
    State(state): State<AppState>,
    Path(vault_id): Path<String>,
    uri: Uri,
) -> Result<Response, VaultApiError> {
    let window = vault_request::credential_window(&uri)?;
    let rows = vaults(&state)?
        .list_credentials(&vault_id, &window)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(page(rows, window.limit, |row: &VaultCredential| {
        row.id.clone()
    }))
    .into_response())
}

/// `GET /v1/vaults/{vault_id}/credentials/{credential_id}`。
#[utoipa::path(
    get,
    path = "/v1/vaults/{vault_id}/credentials/{credential_id}",
    operation_id = "getCredential",
    tag = "vaults",
    description = "Retrieves a credential without its secret value. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`."),
        ("credential_id" = String, Path, description = "Credential id (`cred_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_credential`.")
    ),
    responses(
        (status = 200, description = "Credential (secret value never returned).", body = VaultCredential),
        (status = 400, description = "`unsupported_beta` or `invalid_input` for malformed path ids (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault` or `unknown_credential`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn get_credential(
    State(state): State<AppState>,
    Path((vault_id, credential_id)): Path<(String, String)>,
) -> Result<Response, VaultApiError> {
    let credential = vaults(&state)?
        .get_credential(&vault_id, &credential_id)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(credential).into_response())
}

/// `POST /v1/vaults/{vault_id}/credentials/{credential_id}`：metadata 或轮换。
#[utoipa::path(
    post,
    path = "/v1/vaults/{vault_id}/credentials/{credential_id}",
    operation_id = "updateCredential",
    tag = "vaults",
    description = "Updates credential metadata and/or rotates its secret; an empty body is rejected. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`."),
        ("credential_id" = String, Path, description = "Credential id (`cred_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_credential`.")
    ),
    request_body(
        content = crate::http::openapi::vault_schemas::CredentialUpdateRequest,
        content_type = "application/json",
        description = "`{}` is a valid no-op update; an empty body is rejected with `400 invalid_input`."
    ),
    responses(
        (status = 200, description = "Updated credential (secret value never returned).", body = VaultCredential),
        (status = 400, description = "`unsupported_beta`, `invalid_input`, or `unknown_field` (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault` or `unknown_credential`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract` or `identity_conflict` (concurrent rotation).", body = crate::http::openapi::ErrorEnvelope),
        (status = 413, description = "`body_too_large` (request body exceeds 256 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 415, description = "`unsupported_media_type` (non-empty body without `Content-Type: application/json`).", body = crate::http::openapi::ErrorEnvelope),
        (status = 422, description = "`unsupported_credential_auth` (`auth.type` is `static_bearer` or `mcp_oauth`).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn update_credential(
    State(state): State<AppState>,
    Path((vault_id, credential_id)): Path<(String, String)>,
    headers: HeaderMap,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, VaultApiError> {
    let body =
        vault_request::read_object(body.map_err(from_vault_body_rejection)?, &headers, false)?;
    let input = vault_request::credential_update(body)?;
    let credential = vaults(&state)?
        .update_credential(
            &vault_id,
            &credential_id,
            CredentialPatch {
                metadata: input.metadata,
                secret_value: input.secret_value,
            },
        )
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(credential).into_response())
}

/// `DELETE /v1/vaults/{vault_id}/credentials/{credential_id}`。
#[utoipa::path(
    delete,
    path = "/v1/vaults/{vault_id}/credentials/{credential_id}",
    operation_id = "deleteCredential",
    tag = "vaults",
    description = "Deletes a credential. Vault responses carry `x-peri-swarm-contract: 1` and `Cache-Control: no-store`.",
    params(
        ("vault_id" = String, Path, description = "Vault id (`vault_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_vault`."),
        ("credential_id" = String, Path, description = "Credential id (`cred_<canonical UUIDv7>`); malformed ids return `400 invalid_input`, unknown ids return `404 unknown_credential`.")
    ),
    responses(
        (status = 200, description = "Credential deleted.", body = crate::http::openapi::vault_schemas::CredentialDeleted),
        (status = 400, description = "`unsupported_beta` or `invalid_input` for malformed path ids (Vault error envelope).", body = crate::http::openapi::ErrorEnvelope),
        (status = 401, description = "`unauthorized`; includes `WWW-Authenticate: Bearer`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 404, description = "`unknown_vault` or `unknown_credential`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 405, description = "`method_not_allowed` for an unsupported method on this registered path.", body = crate::http::openapi::ErrorEnvelope),
        (status = 409, description = "`unsupported_contract`.", body = crate::http::openapi::ErrorEnvelope),
        (status = 414, description = "`query_too_large` (request target exceeds 16 KiB).", body = crate::http::openapi::ErrorEnvelope),
        (status = 503, description = "`vaults_disabled` when the Vault service is not attached, `vault_key_unavailable`, or another Vault storage-unavailable code.", body = crate::http::openapi::ErrorEnvelope)
    )
)]
pub async fn delete_credential(
    State(state): State<AppState>,
    Path((vault_id, credential_id)): Path<(String, String)>,
) -> Result<Response, VaultApiError> {
    vaults(&state)?
        .delete_credential(&vault_id, &credential_id)
        .await
        .map_err(VaultApiError::from_vault)?;
    Ok(Json(serde_json::json!({
        "id": credential_id,
        "deleted": true,
        "object": "vault.credential.deleted",
    }))
    .into_response())
}
