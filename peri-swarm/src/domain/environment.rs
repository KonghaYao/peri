//! Official Agents API environments surface (`/v1/agents/environments`).
//!
//! The gateway exposes the **official** shape only: `EnvironmentInfo` carries
//! `id`/`object`/`status`/`type` and the three declared collections. Sandbox
//! identity, workspace path and MCP URL are private bridge facts and never
//! enter these projections (`design §4.6`).
//!
//! `status` is projected from the sandbox service observation; the durable binding
//! row is only the identity. The official vocabulary is internally
//! inconsistent, so the gateway uses one mapping: a reservation that never ran
//! or a start is `pending`, a running sandbox is `ready`, a closing/stopped
//! sandbox is `suspended`, and a provider failure is `failed`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::item::ItemOrder;

/// Official `EnvironmentInfo.object`.
pub const ENVIRONMENT_OBJECT: &str = "agent.environment";

/// Official environment type implemented by this deployment.
pub const OPENAI_HOSTED_ENVIRONMENT: &str = "openai_hosted";

/// Query window for `GET /v1/agents/environments`.
///
/// `after` is the environment id cursor (exclusive in the selected order) and
/// the order is over `logical_env_id`, which is unique and therefore a stable
/// total order. The limit is bounded because every item needs one bridge
/// observation (N+1 by design, not by accident).
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnvironmentsWindow {
    pub order: ItemOrder,
    pub after: Option<String>,
    pub limit: u32,
}

impl EnvironmentsWindow {
    pub const DEFAULT_LIMIT: u32 = 20;
    pub const MAX_LIMIT: u32 = 100;
}

impl Default for EnvironmentsWindow {
    fn default() -> Self {
        Self {
            order: ItemOrder::Desc,
            after: None,
            limit: Self::DEFAULT_LIMIT,
        }
    }
}

/// Official `EnvironmentInfo.status` values this deployment can produce.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum EnvironmentStatus {
    Pending,
    Ready,
    Failed,
    Suspended,
}

impl EnvironmentStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Ready => "ready",
            Self::Failed => "failed",
            Self::Suspended => "suspended",
        }
    }
}

/// Failure attached to a `failed` environment.
///
/// The code is repository-controlled (`sandbox_not_found`, `sandbox_failed`) or
/// a bridge error code; the message is always a fixed public string. Provider
/// detail (paths, hosts, OS errors) is logged internally and never projected,
/// so the public error body never carries a token, URL or workspace path.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct EnvironmentError {
    pub code: String,
    pub message: String,
}

impl EnvironmentError {
    #[must_use]
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
}

/// Official `EnvironmentInfo`.
///
/// Intentionally has no `workspacePath`, `sandboxId`, `runId` or `mcpUrl`:
/// those are internal bridge facts. `error` is a gateway extension (the official
/// object has no such field) and is present only for a failed environment.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OfficialEnvironment {
    pub id: String,
    pub object: String,
    pub status: EnvironmentStatus,
    #[serde(rename = "type")]
    pub kind: String,
    pub files: Vec<Value>,
    pub plugins: Vec<Value>,
    pub skills: Vec<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<EnvironmentError>,
}

impl OfficialEnvironment {
    #[must_use]
    pub fn new(id: &str, status: EnvironmentStatus, error: Option<EnvironmentError>) -> Self {
        Self {
            id: id.to_owned(),
            object: ENVIRONMENT_OBJECT.to_owned(),
            status,
            kind: OPENAI_HOSTED_ENVIRONMENT.to_owned(),
            files: Vec::new(),
            plugins: Vec::new(),
            skills: Vec::new(),
            error,
        }
    }
}

/// One official `CursorPage<EnvironmentInfo>` page.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct EnvironmentPage {
    pub object: String,
    pub data: Vec<OfficialEnvironment>,
    #[schema(required = true)]
    pub first_id: Option<String>,
    #[schema(required = true)]
    pub last_id: Option<String>,
    pub has_more: bool,
}

impl EnvironmentPage {
    #[must_use]
    pub fn new(data: Vec<OfficialEnvironment>, has_more: bool) -> Self {
        let first_id = data.first().map(|environment| environment.id.clone());
        let last_id = data.last().map(|environment| environment.id.clone());
        Self {
            object: "list".to_owned(),
            data,
            first_id,
            last_id,
            has_more,
        }
    }
}

/// Official `EnvironmentFile.object`.
pub const ENVIRONMENT_FILE_OBJECT: &str = "agent.environment.file";

/// 官方契约的逻辑工作区根。
///
/// 沙箱没有 `/workspace` 挂载：桥把这个逻辑根映射到物理
/// `sandbox.workspacePath`（`<root>/<sandboxId>/workspace`）。对外回显始终是
/// 调用方传入的 `/workspace/...` 形式；两者是同一目录的两种引用。
pub const OFFICIAL_WORKSPACE_ROOT: &str = "/workspace";

/// `environments.files.create` 内联字节解码后的上限。
///
/// 官方 SDK 只承诺 `inline.data` 是标准 base64；本部署先按 4 MiB 拒绝，
/// 桥仍保留自己的第二道闸（更大的上限）。
pub const MAX_ENVIRONMENT_FILE_BYTES: usize = 4 * 1024 * 1024;

/// 官方 `EnvironmentFile`。
///
/// 字段名就是官方 snake_case，**不要**加 `rename_all`。刻意不含沙箱物理路径：
/// `path` 是官方逻辑命名空间（`/workspace/...`），物理根只出现在
/// `sandbox.workspacePath`。
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OfficialEnvironmentFile {
    pub environment_id: String,
    pub object: String,
    pub path: String,
    pub size_bytes: u64,
}

impl OfficialEnvironmentFile {
    #[must_use]
    pub fn new(environment_id: &str, path: String, size_bytes: u64) -> Self {
        Self {
            environment_id: environment_id.to_owned(),
            object: ENVIRONMENT_FILE_OBJECT.to_owned(),
            path,
            size_bytes,
        }
    }
}

/// 官方 `TokenPage<EnvironmentFile>`：序列化必须恰好
/// `{data,has_more,next}`（`next` 是下一次请求的 `page`，末页为 `null`）。
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct EnvironmentFilePage {
    pub data: Vec<OfficialEnvironmentFile>,
    pub has_more: bool,
    #[schema(required = true)]
    pub next: Option<String>,
}

/// `GET /v1/agents/environments/{id}/files` 的窗口。
///
/// `path` 是绝对目录（允许恰好 `/workspace`），`page` 是不透明游标，原样
/// 透传给桥；本网关不解析它。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnvironmentFilesWindow {
    pub order: ItemOrder,
    pub path: Option<String>,
    pub page: Option<String>,
    pub limit: u32,
}

impl EnvironmentFilesWindow {
    pub const DEFAULT_LIMIT: u32 = 20;
    pub const MAX_LIMIT: u32 = 100;
}

impl Default for EnvironmentFilesWindow {
    fn default() -> Self {
        Self {
            order: ItemOrder::Desc,
            path: None,
            page: None,
            limit: Self::DEFAULT_LIMIT,
        }
    }
}

/// 已校验的 `environments.files.create` 输入。
///
/// `data` 仍是标准 base64 字符串（桥的线协议要它的原文）；解码只用于校验
/// 规范性与 4 MiB 上限。
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EnvironmentFileRequest {
    pub path: String,
    pub data: String,
}
