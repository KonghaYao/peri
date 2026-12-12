//! Environment create/list/file request parsing.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::pages::EnvironmentsQuery;
use super::CreateSessionBody;
use crate::domain::{
    EnvironmentFileRequest, EnvironmentFilesWindow, EnvironmentKind, EnvironmentsWindow, ErrorCode,
    ErrorKind, ItemOrder, SwarmError, UpdateField, MAX_ENVIRONMENT_FILE_BYTES,
    OFFICIAL_WORKSPACE_ROOT, OPENAI_HOSTED_ENVIRONMENT,
};

#[derive(Debug, Deserialize)]
pub struct EnvironmentBody {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(rename = "environment_id", alias = "environmentId", default)]
    pub environment_id: Option<String>,
    #[serde(default)]
    pub network: UpdateField<Value>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateEnvironmentBody {
    pub environment: EnvironmentCreateBody,
}

/// Official environment create fields.
///
/// `type` is the only field with behavior. Every other recognized field is
/// accepted only when empty (`[]`, `{}` or `null`); a populated value is an
/// explicit `422 unsupported_environment_field`, and a key this gateway does
/// not recognize is a `400 unknown_field`. Unknown keys are collected instead
/// of rejected so the error names the field path.
#[derive(Debug, Deserialize)]
pub struct EnvironmentCreateBody {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

/// Known create fields that are no-ops when empty.
const ENVIRONMENT_CREATE_FIELDS: &[&str] = &[
    "files",
    "setup_commands",
    "packages",
    "network",
    "env",
    "skills",
    "plugins",
    "vault_ids",
    "capability_directories",
    "desktop",
    "environment_template_id",
    "container_size",
];

pub fn resolve_environment(
    body: &CreateSessionBody,
) -> Result<(EnvironmentKind, Option<String>), SwarmError> {
    let Some(environment) = &body.environment else {
        return Ok((EnvironmentKind::None, None));
    };
    if !environment.fields.is_empty() {
        if environment.fields.contains_key("vault_ids") {
            return Err(SwarmError::unsupported_environment_field("vault_ids"));
        }
        if environment.fields.contains_key("env") {
            return Err(SwarmError::unsupported_environment_field("env"));
        }
        if let Some(field) = environment.fields.keys().next() {
            return Err(unknown_environment_field(field));
        }
    }
    if let Some(id) = &environment.environment_id {
        if id.chars().any(char::is_control) {
            return Err(super::metadata::metadata_invalid(
                "environment.environment_id",
                "invalid environment identifier",
            ));
        }
        if id.trim().is_empty() {
            return Err(SwarmError::invalid_input(
                "environment.environment_id must not be empty",
            ));
        }
    }
    let kind = environment.kind.as_deref().unwrap_or("none");
    match kind {
        "none" => {
            if environment.environment_id.is_some() {
                return Err(SwarmError::unsupported_environment(
                    "none with environment_id",
                ));
            }
            Ok((EnvironmentKind::None, None))
        }
        // S8a3a: hosted environments reserve a sandbox workspace. A missing
        // service or an unbound environment id is diagnosed by the service, not here.
        "openai_hosted" => Ok((
            EnvironmentKind::OpenAiHosted,
            environment.environment_id.clone(),
        )),
        other => Err(SwarmError::unsupported_environment(other)),
    }
}

/// Validate the official environment create body.
///
/// This deployment can reserve an `openai_hosted` environment and nothing
/// else. Empty official collections are accepted as no-ops so an SDK that
/// always sends `files: []` / `plugins: []` / `skills: []` works; a populated
/// value is a stated contract gap, not silently dropped.
pub fn resolve_create_environment(body: CreateEnvironmentBody) -> Result<(), SwarmError> {
    let Some(kind) = body.environment.kind.as_deref() else {
        return Err(SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "environment.type is required",
        )
        .with_details(json!({ "field": "environment.type" })));
    };
    if kind != "openai_hosted" {
        return Err(SwarmError::unsupported_environment(kind));
    }
    for (field, value) in &body.environment.fields {
        if !ENVIRONMENT_CREATE_FIELDS.contains(&field.as_str()) {
            return Err(unknown_environment_field(field));
        }
        if !is_empty_environment_value(value) {
            return Err(SwarmError::unsupported_environment_field(field));
        }
    }
    Ok(())
}

fn unknown_environment_field(field: &str) -> SwarmError {
    let path = format!("environment.{field}");
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::UnknownField,
        "unknown environment field",
    )
    .with_details(json!({ "field": path }))
}

/// `[]`, `{}` and `null` are the official "nothing to apply" spellings.
fn is_empty_environment_value(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(values) => values.is_empty(),
        Value::Object(values) => values.is_empty(),
        Value::String(_) | Value::Bool(_) | Value::Number(_) => false,
    }
}

/// Resolve `GET /v1/agents/environments` (`after`, `order`, `limit`, `type`).
///
/// `type` is the official hosting filter; this deployment only implements
/// `openai_hosted`, so any other value is the same stated contract gap as
/// create.
pub fn resolve_environments_window(
    query: &EnvironmentsQuery,
) -> Result<EnvironmentsWindow, SwarmError> {
    let mut after = None;
    let mut limit = None;
    let mut order = None;
    for (name, value) in query {
        match name.as_str() {
            "after" => after = Some(value.clone()),
            "limit" => {
                limit = Some(value.parse::<u32>().map_err(|_| {
                    SwarmError::invalid_query("limit must be a positive integer")
                        .with_details(json!({ "field": "limit", "received": value }))
                })?);
            }
            "order" => order = Some(value.clone()),
            "type" => {
                if value != OPENAI_HOSTED_ENVIRONMENT {
                    return Err(SwarmError::unsupported_environment(value));
                }
            }
            other => {
                return Err(SwarmError::invalid_query(format!(
                    "unknown query parameter `{other}`"
                ))
                .with_details(json!({ "field": other })));
            }
        }
    }
    let limit = limit.unwrap_or(EnvironmentsWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > EnvironmentsWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            EnvironmentsWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        None => ItemOrder::Desc,
    };
    Ok(EnvironmentsWindow {
        order,
        after,
        limit,
    })
}

/// Raw `environments.files` query (`limit`, `order`, `path`, `page`).
pub type EnvironmentFilesQuery = HashMap<String, String>;

/// `POST /v1/agents/environments/{id}/files` body.
///
/// 官方体是 `inline` / `file_id` 两个变体，只有这四个键；未知键自然落到
/// `unknown_field`。四个字段都用 `Option<Value>` 才能给出精确的
/// `details.field`（`file_id` 需要 `422` 而不是 `400`）。
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EnvironmentFileCreateBody {
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub path: Option<Value>,
    #[serde(default)]
    pub data: Option<Value>,
    #[serde(default)]
    pub file_id: Option<Value>,
}

/// 逻辑工作区路径的最大字节数与分量数（与桥的同一约束）。
const MAX_OFFICIAL_PATH_BYTES: usize = 4096;
const MAX_OFFICIAL_PATH_COMPONENTS: usize = 128;

/// 官方 `environments.files` 路径规则的唯一网关实现（计划 §1.1）。
///
/// 规则：绝对 `/workspace` 之下、`/` 分隔、无 `\`/NUL、无空段/`.`/`..`；
/// `/workspace` 之后的第一段不得是 `.codex`、`.managed-agents` 或以
/// `.managed-agents-` 开头；整串不得等于 `/workspace/outputs`（只有 list 的
/// 目录过滤允许恰好 `/workspace`）。桥侧逐字实现同一张表。
///
/// 保留目录（`.codex`、`.managed-agents*`、`/workspace/outputs`）按 **ASCII
/// 大小写不敏感** 比较（`A-Z` 折叠），比官方 SDK 的精确匹配更严格：在
/// 大小写不敏感的 APFS 上 `.Codex` 与 `.codex` 是同一物理目录，网关和桥必须
/// 同时拒绝两种拼写。这是物理安全规则，不是官方契约的放宽或收紧。
pub fn official_workspace_path(path: &str, allow_root: bool) -> Result<(), &'static str> {
    if path.len() > MAX_OFFICIAL_PATH_BYTES {
        return Err("path exceeds the 4096 byte limit");
    }
    if path.contains('\\') {
        return Err("path must use `/` separators");
    }
    if path.contains('\0') {
        return Err("path must not contain NUL");
    }
    if path == OFFICIAL_WORKSPACE_ROOT {
        return if allow_root {
            Ok(())
        } else {
            Err("path must name a file under /workspace/")
        };
    }
    let Some(rest) = path.strip_prefix("/workspace/") else {
        return Err("path must be an absolute path under /workspace");
    };
    let mut segments = rest.split('/');
    let first = segments.next().unwrap_or_default();
    let mut components = 0;
    for segment in std::iter::once(first).chain(segments) {
        if segment.is_empty() {
            return Err("path must not contain empty segments");
        }
        if matches!(segment, "." | "..") {
            return Err("path must not contain `.` or `..` segments");
        }
        components += 1;
        if components > MAX_OFFICIAL_PATH_COMPONENTS {
            return Err("path has too many components");
        }
    }
    let first_folded = first.to_ascii_lowercase();
    if matches!(first_folded.as_str(), ".codex" | ".managed-agents")
        || first_folded.starts_with(".managed-agents-")
    {
        return Err("path must not target a reserved directory");
    }
    if path.eq_ignore_ascii_case("/workspace/outputs") {
        return Err("path must not be the reserved outputs directory");
    }
    Ok(())
}

fn invalid_file_path(field: &str, received: &str, reason: &str) -> SwarmError {
    SwarmError::new(
        ErrorKind::BadRequest,
        ErrorCode::InvalidRequest,
        "path is not a valid workspace path",
    )
    .with_details(json!({ "field": field, "received": received, "reason": reason }))
}

fn file_string_field<'a>(value: Option<&'a Value>, field: &str) -> Result<&'a str, SwarmError> {
    value.and_then(Value::as_str).ok_or_else(|| {
        SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            format!("{field} is required and must be a string"),
        )
        .with_details(json!({ "field": field }))
    })
}

/// 内联字节必须是**规范的标准 base64**（含 padding、无尾部多余位），且解码
/// 后不超过 4 MiB。`file_id` 变体在解析阶段就以 `422` 拒绝。
pub fn resolve_environment_file_create(
    body: EnvironmentFileCreateBody,
) -> Result<EnvironmentFileRequest, SwarmError> {
    match body.kind.as_deref() {
        Some("inline") => {
            let path = file_string_field(body.path.as_ref(), "path")?;
            official_workspace_path(path, false)
                .map_err(|reason| invalid_file_path("path", path, reason))?;
            let data = file_string_field(body.data.as_ref(), "data")?;
            use base64::Engine as _;
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(data)
                .map_err(|_| {
                    SwarmError::new(
                        ErrorKind::BadRequest,
                        ErrorCode::InvalidRequest,
                        "data must be canonical standard base64",
                    )
                    .with_details(json!({ "field": "data", "reason": "invalid_base64" }))
                })?;
            if decoded.len() > MAX_ENVIRONMENT_FILE_BYTES {
                return Err(SwarmError::environment_file_too_large(
                    "data",
                    MAX_ENVIRONMENT_FILE_BYTES,
                ));
            }
            Ok(EnvironmentFileRequest {
                path: path.to_owned(),
                data: data.to_owned(),
            })
        }
        Some("file_id") => Err(SwarmError::environment_file_file_id_unsupported()),
        Some(other) => Err(SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "type must be `inline` or `file_id`",
        )
        .with_details(json!({ "field": "type", "received": other }))),
        None => Err(SwarmError::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidRequest,
            "type is required",
        )
        .with_details(json!({ "field": "type" }))),
    }
}

/// Resolve `GET …/files` (`limit`, `order`, `path`, `page`).
///
/// `page` 是桥编码的不透明游标，网关原样透传；`path` 走与 create 相同的
/// 规则，但允许恰好 `/workspace`（目录过滤的根）。
pub fn resolve_environment_files_window(
    query: &EnvironmentFilesQuery,
) -> Result<EnvironmentFilesWindow, SwarmError> {
    let mut limit = None;
    let mut order = None;
    let mut path = None;
    let mut page = None;
    for (name, value) in query {
        match name.as_str() {
            "limit" => {
                limit = Some(value.parse::<u32>().map_err(|_| {
                    SwarmError::invalid_query("limit must be a positive integer")
                        .with_details(json!({ "field": "limit", "received": value }))
                })?);
            }
            "order" => order = Some(value.clone()),
            "path" => {
                official_workspace_path(value, true)
                    .map_err(|reason| invalid_file_path("path", value, reason))?;
                path = Some(value.clone());
            }
            "page" => page = Some(value.clone()),
            other => {
                return Err(SwarmError::invalid_query(format!(
                    "unknown query parameter `{other}`"
                ))
                .with_details(json!({ "field": other })));
            }
        }
    }
    let limit = limit.unwrap_or(EnvironmentFilesWindow::DEFAULT_LIMIT);
    if limit == 0 || limit > EnvironmentFilesWindow::MAX_LIMIT {
        return Err(SwarmError::invalid_query(format!(
            "limit must be within 1..={}",
            EnvironmentFilesWindow::MAX_LIMIT
        ))
        .with_details(json!({ "field": "limit", "received": limit })));
    }
    let order = match order.as_deref() {
        Some(value) => ItemOrder::parse(value)?,
        None => ItemOrder::Desc,
    };
    Ok(EnvironmentFilesWindow {
        order,
        path,
        page,
        limit,
    })
}
