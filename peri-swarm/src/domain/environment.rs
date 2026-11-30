//! Official Agents API environments surface (`/v1/agents/environments`).
//!
//! The gateway exposes the **official** shape only: `EnvironmentInfo` carries
//! `id`/`object`/`status`/`type` and the three declared collections. Sandbox
//! identity, workspace path and MCP URL are private bridge facts and never
//! enter these projections (`design §4.6`).
//!
//! `status` is projected from the Bun bridge observation; the durable binding
//! row is only the identity. The official vocabulary is internally
//! inconsistent, so the gateway uses one mapping: a reservation or start is
//! `pending`, a running sandbox is `ready`, a closing/stopped sandbox is
//! `suspended`, and a provider failure is `failed`.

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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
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
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EnvironmentPage {
    pub object: String,
    pub data: Vec<OfficialEnvironment>,
    pub first_id: Option<String>,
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
