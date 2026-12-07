//! Official Registry `/v0.1` JSON DTOs（list / search / versions / detail）。

use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashMap;

/// `GET /v0.1/servers` 列表 / 搜索 / 版本列表响应。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegistryListResponse {
    #[serde(default)]
    pub servers: Vec<RegistryServerListItem>,
    #[serde(default)]
    pub metadata: RegistryListMetadata,
}

/// 列表项：内嵌 `server` + 外层 `_meta`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegistryServerListItem {
    pub server: RegistryServerJson,
    #[serde(default, rename = "_meta")]
    pub meta: Option<HashMap<String, Value>>,
}

/// 单条详情（`/versions/latest` 或 `/versions/{version}`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RegistryServerDetail {
    pub server: RegistryServerJson,
    #[serde(default, rename = "_meta")]
    pub meta: Option<HashMap<String, Value>>,
}

/// 列表分页元数据。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
#[serde(rename_all = "camelCase")]
pub struct RegistryListMetadata {
    #[serde(default)]
    pub count: Option<u64>,
    #[serde(default)]
    pub next_cursor: Option<String>,
}

/// `server.json` 主体（只取 Phase 1 转换所需字段；未知字段忽略）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryServerJson {
    pub name: String,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    pub version: String,
    #[serde(default)]
    pub packages: Vec<RegistryPackage>,
    #[serde(default)]
    pub remotes: Vec<RegistryRemote>,
}

/// 包候选。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryPackage {
    pub registry_type: String,
    #[serde(default)]
    pub registry_base_url: Option<String>,
    pub identifier: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub runtime_hint: Option<String>,
    #[serde(default)]
    pub transport: Option<PackageTransport>,
    #[serde(default)]
    pub runtime_arguments: Vec<RegistryArgument>,
    #[serde(default)]
    pub package_arguments: Vec<RegistryArgument>,
    #[serde(default)]
    pub environment_variables: Vec<RegistryEnvironmentVariable>,
    /// 声明了完整性哈希但当前链路无法核验 → 转换拒绝该候选。
    #[serde(default)]
    pub file_sha256: Option<String>,
}

/// 包传输声明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PackageTransport {
    #[serde(rename = "type")]
    pub transport_type: String,
}

/// 运行时 / 包参数（Phase 1 仅识别可验证的 `-y` / `--yes`）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryArgument {
    #[serde(rename = "type")]
    pub arg_type: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub value_hint: Option<String>,
    #[serde(default)]
    pub is_required: Option<bool>,
    #[serde(default)]
    pub is_repeated: Option<bool>,
    #[serde(flatten)]
    pub extra: HashMap<String, Value>,
}

/// 环境变量声明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryEnvironmentVariable {
    pub name: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub is_required: Option<bool>,
    #[serde(default)]
    pub is_secret: Option<bool>,
}

/// 远程端点候选。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryRemote {
    #[serde(rename = "type")]
    pub remote_type: String,
    pub url: String,
    #[serde(default)]
    pub headers: Vec<RegistryHeader>,
}

/// HTTP 头声明（可含 `{VAR}` 模板与 variables）。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryHeader {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub is_required: Option<bool>,
    #[serde(default)]
    pub is_secret: Option<bool>,
    #[serde(default)]
    pub variables: HashMap<String, RegistryVariableDecl>,
}

/// Header / URL 变量声明。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryVariableDecl {
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub is_required: Option<bool>,
    #[serde(default)]
    pub is_secret: Option<bool>,
    #[serde(default)]
    pub default: Option<String>,
}

/// 官方 `_meta["io.modelcontextprotocol.registry/official"]` 形状。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct RegistryOfficialMeta {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub is_latest: Option<bool>,
    #[serde(default)]
    pub published_at: Option<String>,
    #[serde(default)]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub status_changed_at: Option<String>,
}
