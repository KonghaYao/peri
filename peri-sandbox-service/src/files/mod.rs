//! 文件桥：`GET|POST /v1/sandboxes/{id}/files`。
//!
//! 只读面（S4）与 Bun `swarm/server.ts::listFiles` 的顺序一致：先 `describe`
//! （未知 404、布局不受管理 409），再校验 `order` → `limit` → `page`，最后才校验
//! `path`。冷态（`reserved`/`stopped`）也能列：只读 `<root>/<sandboxId>/workspace`，
//! 不 `ensure`、不起 worker，也不信任 `bindings.workspacePath`——绑定里的路径只
//! 用来与派生路径比对，不一致时按基线返回 409 `file_conflict`。
//!
//! 写入面（S5）在 [`write`]：12/8 MiB 闸门、全局准入、每目标串行、锚定原子写与
//! 删除屏障；删除接口不在文件桥范围（客户端没有删除调用）。

use std::path::Path;

use axum::extract::{OriginalUri, State};
use axum::http::{StatusCode, Uri};
use axum::response::{IntoResponse, Response};

use crate::admin::{self, AdminState};
use crate::bindings::is_sandbox_id;
use crate::errors::{ErrorCode, SwarmError};
use crate::lifecycle::SandboxDescription;

use self::cursor::{decode_cursor, FileOrder};
use self::list::ListOptions;
use self::path::WORKSPACE_ROOT;

mod bridge;
#[cfg(unix)]
mod confined;
#[cfg(not(unix))]
#[path = "confined_stub.rs"]
mod confined;
mod cursor;
mod list;
mod path;
pub(crate) mod v1;
#[cfg(unix)]
mod walk;
#[cfg(not(unix))]
#[path = "walk_stub.rs"]
mod walk;
mod write;

pub(crate) use self::bridge::FileBridge;
pub(crate) use self::list::FilePage;
pub(crate) use self::write::write_file;

/// 文件桥接受的解码后大小上限；超出是 413 `file_too_large`。
pub(crate) const MAX_FILE_BYTES: usize = 8 * 1024 * 1024;
/// 请求体（base64 + JSON 外壳）上限；声明超限时不读 body。
pub(crate) const MAX_FILE_REQUEST_BYTES: usize = 12 * 1024 * 1024;

/// 一次列表最多访问的目录项数；超出是 413 `file_too_large`。
const MAX_LIST_ENTRIES: usize = 50_000;
/// `limit` 缺省值。
const DEFAULT_LIST_LIMIT: usize = 20;
/// `limit` 上限。
const MAX_LIST_LIMIT: usize = 100;

const SANDBOX_NOT_RUNNING: &str = "sandbox is not running.";
const UNMANAGED_BRIDGE: &str = "workspace layout is not managed by this bridge.";

/// `GET /v1/sandboxes/{id}/files`。
pub(crate) async fn list_files(
    State(state): State<AdminState>,
    OriginalUri(uri): OriginalUri,
) -> Response {
    match list_files_inner(&state, &uri).await {
        Ok(page) => admin::serialized_response(StatusCode::OK, &page),
        Err(error) => error.into_response(),
    }
}

/// 文件桥的 405：`Allow` 沿用 Bun 的 `GET, POST`。
pub(crate) async fn allow_files() -> Response {
    admin::method_not_allowed("GET, POST")
}

async fn list_files_inner(state: &AdminState, uri: &Uri) -> Result<FilePage, SwarmError> {
    let logical_env_id = decode_files_id(uri)?;
    let manager = state.manager();
    let description = manager
        .describe(&logical_env_id)
        .await
        .ok_or_else(|| SwarmError::new(ErrorCode::SandboxNotFound, SANDBOX_NOT_RUNNING))?;
    assert_managed_workspace(manager.root(), &description)?;

    // 顺序照 `listFiles`：workspace 先定位，再 order → limit → page，最后 path。
    let query = uri.query();
    let order = FileOrder::parse(query_param(query, "order").as_deref())?;
    let limit = parse_limit(query_param(query, "limit").as_deref())?;
    let after = query_param(query, "page")
        .map(|value| decode_cursor(&value, order))
        .transpose()?;
    let dir = query_param(query, "path").unwrap_or_else(|| WORKSPACE_ROOT.to_owned());
    list::list_workspace_files(
        manager.root(),
        &description.sandbox_id,
        ListOptions {
            dir,
            order,
            limit,
            after,
        },
    )
    .await
}

/// 只服务 `<root>/<sandboxId>/workspace`；`bindings.workspacePath` 不参与定位。
///
/// 绑定里的路径只用来与派生路径比对：被编辑过的 `bindings.json` 能改出任意绝对
/// 路径，按它读取会把文件面引出受管理根目录，因此不一致即 409。
fn assert_managed_workspace(
    root: &Path,
    description: &SandboxDescription,
) -> Result<(), SwarmError> {
    let unmanaged = || SwarmError::new(ErrorCode::FileConflict, UNMANAGED_BRIDGE);
    if !is_sandbox_id(&description.sandbox_id) {
        return Err(unmanaged());
    }
    let expected = root.join(&description.sandbox_id).join("workspace");
    let expected_text = expected.to_str().ok_or_else(unmanaged)?;
    // Bun 存的是输入根字符串（未 realpath）；macOS `/tmp` 与服务 canonical 根
    // `/private/tmp` 指向同一位置时必须仍视为受管理工作区（迁移契约）。
    if !crate::paths::same_resolved_path(
        Path::new(&description.workspace_path),
        Path::new(expected_text),
    ) {
        return Err(unmanaged());
    }
    Ok(())
}

/// 从 `/v1/sandboxes/{id}/files` 取原始段并做严格解码（`GET /v1/sandboxes/{id}` 同一套）。
fn decode_files_id(uri: &Uri) -> Result<String, SwarmError> {
    let raw_segment = uri
        .path()
        .strip_prefix("/v1/sandboxes/")
        .and_then(|rest| rest.strip_suffix("/files"))
        .ok_or_else(|| SwarmError::new(ErrorCode::NotFound, "route not found."))?;
    let logical_env_id = admin::decode_uri_component(raw_segment).ok_or_else(|| {
        SwarmError::new(
            ErrorCode::InvalidRequest,
            "logicalEnvId is not valid URL encoding.",
        )
    })?;
    admin::validate_logical_env_id(&logical_env_id)?;
    if admin::is_vault_logical_env_id(&logical_env_id) {
        return Err(admin::vault_refusal());
    }
    Ok(logical_env_id)
}

/// `URLSearchParams.get` 语义：第一个匹配键胜出，`+` 是空格，非法 `%` 原样保留。
fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (raw_key, raw_value) = pair.split_once('=').unwrap_or((pair, ""));
        if admin::decode_form_component(raw_key) == key {
            return Some(admin::decode_form_component(raw_value));
        }
    }
    None
}

/// `limit`：只接受十进制数字，1..=100；缺省 20。
fn parse_limit(value: Option<&str>) -> Result<usize, SwarmError> {
    let Some(value) = value else {
        return Ok(DEFAULT_LIST_LIMIT);
    };
    let invalid = || {
        SwarmError::new(
            ErrorCode::InvalidRequest,
            format!("limit must be an integer between 1 and {MAX_LIST_LIMIT}."),
        )
    };
    if value.is_empty() || !value.bytes().all(|byte| byte.is_ascii_digit()) {
        return Err(invalid());
    }
    let limit: usize = value.parse().map_err(|_| invalid())?;
    if !(1..=MAX_LIST_LIMIT).contains(&limit) {
        return Err(invalid());
    }
    Ok(limit)
}

#[cfg(all(test, unix))]
#[path = "mod_test.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "fixture_test.rs"]
mod fixture_tests;
