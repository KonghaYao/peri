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
