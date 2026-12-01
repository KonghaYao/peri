//! Vault REST 请求解析（设计稿 §1.1–§1.3）。
//!
//! 这里不使用 `deny_unknown_fields` 的 serde 投影：官方 Vault 错误信封要求固定的
//! `type` / `param`，而 serde 的 rejection 原文会拼接未信任的键名。所有字段因此
//! 手工校验，错误只携带固定字段路径与固定文字。

use std::collections::BTreeSet;

use axum::body::Bytes;
use axum::http::{header::CONTENT_TYPE, HeaderMap, Uri};
use serde_json::{Map, Value};

use super::error::VaultApiError;
use crate::domain::ItemOrder;
use crate::vaults::limits::{DEFAULT_LIST_LIMIT, MAX_LIST_LIMIT};
use crate::vaults::model::{
    EnvironmentVariableAuth, Metadata, Networking, SecretValue, VaultPatch, VaultWindow,
};
use crate::vaults::{validation, VaultError};

/// 创建 Vault 的解析结果；省略 `name` 为 `null`，省略 `metadata` 为 `{}`。
pub(crate) struct VaultCreateInput {
    pub name: Option<String>,
    pub metadata: Metadata,
}

/// credential 创建：`name` 必填，`metadata` 缺省 `{}`，`auth` 必须实现。
pub(crate) struct CredentialCreateInput {
    pub name: String,
    pub metadata: Metadata,
    pub auth: EnvironmentVariableAuth,
}

/// credential 更新：只允许 `metadata` 与可选的轮换 `auth`。
pub(crate) struct CredentialUpdateInput {
    pub metadata: Option<Metadata>,
    pub secret_value: Option<SecretValue>,
}

/// 读取一个 JSON 对象请求体。
///
/// - `allow_empty` 只对 Vault create/update 为真；空 body 表示“全部省略”。
/// - 非空 body 必须声明 `Content-Type: application/json`。
/// - 解析失败一律返回固定 `invalid_input`，不带 serde 原文。
pub(crate) fn read_object(
    body: Bytes,
    headers: &HeaderMap,
    allow_empty: bool,
) -> Result<Option<Map<String, Value>>, VaultApiError> {
    if body.is_empty() {
        return if allow_empty {
            Ok(None)
        } else {
            Err(VaultApiError::invalid_body())
        };
    }
    if !is_json_content_type(headers) {
        return Err(VaultApiError::unsupported_media_type());
    }
    match serde_json::from_slice::<Value>(&body) {
        Ok(Value::Object(map)) => Ok(Some(map)),
        Ok(_) => Err(VaultApiError::invalid_body()),
        Err(_) => Err(VaultApiError::invalid_json()),
    }
}

fn is_json_content_type(headers: &HeaderMap) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
        })
}

pub(crate) fn vault_create(
    body: Option<Map<String, Value>>,
) -> Result<VaultCreateInput, VaultApiError> {
    let mut name = None;
    let mut metadata = Metadata::new();
    for (key, value) in body.unwrap_or_default() {
        match key.as_str() {
            "name" => name = optional_name(value)?,
            "metadata" => metadata = metadata_value(value)?,
            _ => return Err(VaultApiError::unknown_field(None)),
        }
    }
    Ok(VaultCreateInput { name, metadata })
}

pub(crate) fn vault_update(body: Option<Map<String, Value>>) -> Result<VaultPatch, VaultApiError> {
    let mut patch = VaultPatch::default();
    for (key, value) in body.unwrap_or_default() {
        match key.as_str() {
            // 省略保留；显式 null 清除。
            "name" => patch.name = Some(optional_name(value)?),
            // 省略保留；对象整份替换，`{}` 清除；null 不接受。
            "metadata" => patch.metadata = Some(metadata_value(value)?),
            _ => return Err(VaultApiError::unknown_field(None)),
        }
    }
    Ok(patch)
}

pub(crate) fn credential_create(
    body: Option<Map<String, Value>>,
) -> Result<CredentialCreateInput, VaultApiError> {
    let Some(mut fields) = body else {
        return Err(VaultApiError::invalid_body());
    };
    let name = match fields.remove("name") {
        Some(Value::String(name)) => name,
        _ => return Err(VaultApiError::invalid_input("name")),
    };
    let metadata = match fields.remove("metadata") {
        Some(value) => metadata_value(value)?,
        None => Metadata::new(),
    };
    let auth = match fields.remove("auth") {
        Some(value) => credential_auth(value)?,
        None => return Err(VaultApiError::invalid_input("auth")),
    };
    if !fields.is_empty() {
        return Err(VaultApiError::unknown_field(None));
    }
    Ok(CredentialCreateInput {
        name,
        metadata,
        auth,
    })
}

pub(crate) fn credential_update(
    body: Option<Map<String, Value>>,
) -> Result<CredentialUpdateInput, VaultApiError> {
    let Some(mut fields) = body else {
        return Err(VaultApiError::invalid_body());
    };
    // name 只在创建时设置；body 中的 vault_id 也不属于官方 rotate schema。
    if fields.contains_key("name") || fields.contains_key("vault_id") {
        return Err(VaultApiError::unknown_field(None));
    }
    let metadata = match fields.remove("metadata") {
        Some(Value::Null) => return Err(VaultApiError::invalid_input("metadata")),
        Some(value) => Some(metadata_value(value)?),
        None => None,
    };
    let secret_value = match fields.remove("auth") {
        Some(value) => Some(rotate_auth(value)?),
        None => None,
    };
    if !fields.is_empty() {
        return Err(VaultApiError::unknown_field(None));
    }
    Ok(CredentialUpdateInput {
        metadata,
        secret_value,
    })
}

fn optional_name(value: Value) -> Result<Option<String>, VaultApiError> {
    match value {
        Value::Null => Ok(None),
        Value::String(name) => Ok(Some(name)),
        _ => Err(VaultApiError::invalid_input("name")),
    }
}

fn metadata_value(value: Value) -> Result<Metadata, VaultApiError> {
    let Value::Object(fields) = value else {
        return Err(VaultApiError::invalid_input("metadata"));
    };
    let mut metadata = Metadata::new();
    for (key, value) in fields {
        let Value::String(value) = value else {
            return Err(VaultApiError::invalid_input("metadata"));
        };
        metadata.insert(key, value);
    }
    validation::metadata_fields(&metadata).map_err(VaultApiError::from_vault)?;
    Ok(metadata)
}

fn credential_auth(value: Value) -> Result<EnvironmentVariableAuth, VaultApiError> {
    let Value::Object(mut fields) = value else {
        return Err(VaultApiError::invalid_input("auth"));
    };
    expect_implemented_type(&mut fields, "auth.type")?;
    let secret_name = match fields.remove("secret_name") {
        Some(Value::String(name)) => name,
        _ => return Err(VaultApiError::invalid_input("auth.secret_name")),
    };
    validation::secret_name(&secret_name).map_err(VaultApiError::from_vault)?;
    let secret_value = match fields.remove("secret_value") {
        Some(Value::String(value)) => SecretValue::new(value).map_err(VaultApiError::from_vault)?,
        _ => return Err(VaultApiError::invalid_input("auth.secret_value")),
    };
    let networking = match fields.remove("networking") {
        Some(value) => networking(value)?,
        None => return Err(VaultApiError::invalid_input("auth.networking")),
    };
    if !fields.is_empty() {
        return Err(VaultApiError::unknown_field(Some("auth")));
    }
    Ok(EnvironmentVariableAuth {
        secret_name,
        networking,
        secret_value,
    })
}

/// 轮换 schema 只有 `type` 与 `secret_value`。`secret_name` / `networking` 不可修改；
/// 出现它们（或其他键）按未知字段拒绝，避免静默忽略“改名/改目标”。
fn rotate_auth(value: Value) -> Result<SecretValue, VaultApiError> {
    let Value::Object(mut fields) = value else {
        return Err(VaultApiError::invalid_input("auth"));
    };
    expect_implemented_type(&mut fields, "auth.type")?;
    let secret_value = match fields.remove("secret_value") {
        Some(Value::String(value)) => SecretValue::new(value).map_err(VaultApiError::from_vault)?,
        _ => return Err(VaultApiError::invalid_input("auth.secret_value")),
    };
    if !fields.is_empty() {
        return Err(VaultApiError::unknown_field(Some("auth")));
    }
    Ok(secret_value)
}

/// 已知但首版未实现的 auth 类型固定 422；未知判别符 400（设计稿 §1.2）。
fn expect_implemented_type(
    fields: &mut Map<String, Value>,
    param: &'static str,
) -> Result<(), VaultApiError> {
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        _ => return Err(VaultApiError::invalid_input(param)),
    };
    match kind.as_str() {
        "environment_variable" => Ok(()),
        "static_bearer" | "mcp_oauth" => Err(VaultApiError::unsupported_credential_auth()),
        _ => Err(VaultApiError::invalid_input(param)),
    }
}

fn networking(value: Value) -> Result<Networking, VaultApiError> {
    let Value::Object(mut fields) = value else {
        return Err(VaultApiError::invalid_input("auth.networking"));
    };
    let kind = match fields.remove("type") {
        Some(Value::String(kind)) => kind,
        _ => return Err(VaultApiError::invalid_input("auth.networking.type")),
    };
    let networking = match kind.as_str() {
        "limited" => {
            let hosts = match fields.remove("allowed_hosts") {
                Some(Value::Array(values)) => values
                    .into_iter()
                    .map(|value| match value {
                        Value::String(host) => Ok(host),
                        _ => Err(VaultApiError::invalid_input(
                            "auth.networking.allowed_hosts",
                        )),
                    })
                    .collect::<Result<Vec<_>, _>>()?,
                _ => {
                    return Err(VaultApiError::invalid_input(
                        "auth.networking.allowed_hosts",
                    ))
                }
            };
            Networking::Limited {
                allowed_hosts: hosts,
            }
        }
        "unrestricted" => {
            if fields.contains_key("allowed_hosts") {
                return Err(VaultApiError::invalid_input("auth.networking"));
            }
            Networking::Unrestricted
        }
        _ => return Err(VaultApiError::invalid_input("auth.networking.type")),
    };
    if !fields.is_empty() {
        return Err(VaultApiError::unknown_field(Some("auth.networking")));
    }
    validation::networking(networking).map_err(VaultApiError::from_vault)
}

pub(crate) fn vault_window(uri: &Uri) -> Result<VaultWindow, VaultApiError> {
    list_window(uri, validation::vault_id)
}

pub(crate) fn credential_window(uri: &Uri) -> Result<VaultWindow, VaultApiError> {
    list_window(uri, validation::credential_id)
}

/// 解析 `after` / `limit` / `order` / `status` / `metadata[key]`。
///
/// 重复参数、标量与数组混用都按 `invalid_query` 拒绝；`after` 为空视为未给。
fn list_window(
    uri: &Uri,
    check_after: impl Fn(&str) -> Result<(), VaultError>,
) -> Result<VaultWindow, VaultApiError> {
    let mut window = VaultWindow {
        limit: DEFAULT_LIST_LIMIT,
        ..VaultWindow::default()
    };
    let mut seen = BTreeSet::new();
    let mut statuses = BTreeSet::new();
    let mut scalar_status = false;
    let mut array_status = false;
    let Some(query) = uri.query() else {
        return Ok(window);
    };
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        let key = key.as_ref();
        let value = value.as_ref();
        match key {
            "after" => {
                unique(&mut seen, key)?;
                if !value.is_empty() {
                    check_after(value).map_err(|_| VaultApiError::invalid_query("after"))?;
                    window.after = Some(value.to_owned());
                }
            }
            "limit" => {
                unique(&mut seen, key)?;
                let limit = value
                    .parse::<u32>()
                    .map_err(|_| VaultApiError::invalid_query("limit"))?;
                if !(1..=MAX_LIST_LIMIT).contains(&limit) {
                    return Err(VaultApiError::invalid_query("limit"));
                }
                window.limit = limit;
            }
            "order" => {
                unique(&mut seen, key)?;
                window.order = match value {
                    "asc" => ItemOrder::Asc,
                    "desc" => ItemOrder::Desc,
                    _ => return Err(VaultApiError::invalid_query("order")),
                };
            }
            "status" => {
                scalar_status = true;
                unique(&mut seen, key)?;
                statuses.insert(status(value)?);
            }
            "status[]" => {
                array_status = true;
                if !statuses.insert(status(value)?) {
                    return Err(VaultApiError::invalid_query("status"));
                }
            }
            _ => {
                let Some(raw) = key
                    .strip_prefix("metadata[")
                    .and_then(|rest| rest.strip_suffix(']'))
                else {
                    return Err(VaultApiError::unknown_query());
                };
                if raw.is_empty() || raw.contains(['[', ']']) || window.metadata.contains_key(raw) {
                    return Err(VaultApiError::invalid_query("metadata"));
                }
                window.metadata.insert(raw.to_owned(), value.to_owned());
            }
        }
    }
    if scalar_status && array_status {
        return Err(VaultApiError::invalid_query("status"));
    }
    validation::metadata_fields(&window.metadata)
        .map_err(|_| VaultApiError::invalid_query("metadata"))?;
    // 首版没有 archived 记录：只请求 archived 时为合法空页。
    window.include_active = statuses.is_empty() || statuses.contains("active");
    Ok(window)
}

fn unique(seen: &mut BTreeSet<String>, key: &str) -> Result<(), VaultApiError> {
    if seen.insert(key.to_owned()) {
        Ok(())
    } else {
        Err(VaultApiError::invalid_query(fixed_query_param(key)))
    }
}

fn fixed_query_param(key: &str) -> &'static str {
    match key {
        "after" => "after",
        "limit" => "limit",
        "order" => "order",
        "status" => "status",
        _ => "query",
    }
}

fn status(value: &str) -> Result<&'static str, VaultApiError> {
    match value {
        "active" => Ok("active"),
        "archived" => Ok("archived"),
        _ => Err(VaultApiError::invalid_query("status")),
    }
}
