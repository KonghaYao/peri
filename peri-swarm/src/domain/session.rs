use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::domain::item::ItemOrder;
use crate::domain::session_agent::SessionAgentResource;

/// Official `metadata` limits (`SessionCreateParams.metadata`).
pub const MAX_METADATA_PAIRS: usize = 16;
pub const MAX_METADATA_KEY_CHARS: usize = 64;
pub const MAX_METADATA_VALUE_CHARS: usize = 512;

/// Default prompt cache lifetime (`SessionCreateParams.PromptCacheOptions.ttl`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub enum PromptCacheTtl {
    #[serde(rename = "30m")]
    ThirtyMinutes,
    #[serde(rename = "12h")]
    TwelveHours,
}

impl PromptCacheTtl {
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "30m" => Some(Self::ThirtyMinutes),
            "12h" => Some(Self::TwelveHours),
            _ => None,
        }
    }

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ThirtyMinutes => "30m",
            Self::TwelveHours => "12h",
        }
    }
}

/// Persisted `prompt_cache_options`: `{"ttl": "30m" | "12h"}`.
///
/// A session with no configured value stores `NULL`; on the wire `null` clears
/// it. An input object without `ttl` is the official default `30m`, not
/// "unset".
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PromptCacheOptions {
    pub ttl: PromptCacheTtl,
}

impl PromptCacheOptions {
    #[must_use]
    pub fn new(ttl: PromptCacheTtl) -> Self {
        Self { ttl }
    }
}

/// Query window for `GET /v1/agents/sessions` (`SessionListParams`).
///
/// `after` is the official id cursor and is exclusive in the selected order.
/// The order is over `logical_id` (the public session id), which is unique and
/// therefore a stable total order; `created_at` is not used because two
/// sessions can share a timestamp.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SessionsWindow {
    pub order: ItemOrder,
    pub after: Option<String>,
    pub limit: u32,
    pub agent_id: Option<String>,
    pub metadata: BTreeMap<String, String>,
}

impl SessionsWindow {
    /// Gateway default for a session page. The official SDK always sends an
    /// explicit `limit` when it auto-paginates, so this only affects direct
    /// callers.
    pub const DEFAULT_LIMIT: u32 = 20;
    pub const MAX_LIMIT: u32 = 500;
}

/// One `CursorPage<AgentSession>` page.
///
/// Serialized by hand so one `has_more` value is emitted under both the
/// official snake_case name and the camelCase name the rest of the gateway
/// uses, matching [`crate::domain::ItemPage`].
#[derive(Clone, Debug)]
pub struct SessionPage {
    pub object: String,
    pub data: Vec<SessionView>,
    pub has_more: bool,
    /// Id of the last session in page order; `None` on an empty page.
    pub next_cursor: Option<String>,
}

impl SessionPage {
    #[must_use]
    pub fn new(data: Vec<SessionView>, has_more: bool, next_cursor: Option<String>) -> Self {
        Self {
            object: "list".to_owned(),
            data,
            has_more,
            next_cursor,
        }
    }
}

impl Serialize for SessionPage {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeStruct;
        let mut page = serializer.serialize_struct("SessionPage", 5)?;
        page.serialize_field("object", &self.object)?;
        page.serialize_field("data", &self.data)?;
        page.serialize_field("has_more", &self.has_more)?;
        page.serialize_field("hasMore", &self.has_more)?;
        page.serialize_field("nextCursor", &self.next_cursor)?;
        page.end()
    }
}

/// `sessions.delete` response (`AgentSessionDeleted`).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct SessionDeleted {
    pub id: String,
    pub object: String,
    pub deleted: bool,
}

impl SessionDeleted {
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            object: "agent.session.deleted".to_owned(),
            deleted: true,
        }
    }
}

/// Durable session state exposed by `GET /v1/agents/sessions/{logicalId}`.
///
/// `Creating` is the durable "identity reserved, host not live yet" state: the
/// row is written before the Peri session exists, so an interrupted create can
/// reconcile against the persisted `root_session_id` instead of minting a new
/// one (`design §3`).
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum SessionState {
    Creating,
    Idle,
    Running,
    Recovering,
    Stopped,
    Failed,
    /// 专用预留已登记，但未提交过启动授权；也用于已显式排空的原 root。
    VaultCreating,
    /// 已授权打开专用 run；缺原 actor 句柄时不得当作 VaultCreating 接手。
    VaultOpening,
    /// 专用 fence/close 与持久变更互斥。
    VaultMutating,
    /// 仅由显式维护排空解除；不是停止证明。
    VaultStopUnconfirmed,
}

impl SessionState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Idle => "idle",
            Self::Running => "running",
            Self::Recovering => "recovering",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
            Self::VaultCreating => "vault_creating",
            Self::VaultOpening => "vault_opening",
            Self::VaultMutating => "vault_mutating",
            Self::VaultStopUnconfirmed => "vault_stop_unconfirmed",
        }
    }

    pub(crate) fn blocks_vault_admission(self) -> bool {
        matches!(
            self,
            Self::Stopped | Self::VaultMutating | Self::VaultStopUnconfirmed
        )
    }

    pub(crate) fn blocks_vault_input(self) -> bool {
        self.blocks_vault_admission()
            || matches!(
                self,
                Self::Creating | Self::VaultCreating | Self::VaultOpening
            )
    }
}

/// Official `sessions.retrieve` status (`openai@7.60.0` `agents.ts`).
///
/// `requires_action` is derived from a **current** pending approval only; the
/// durable row keeps saying `running`, and a settled/expired approval stops
/// projecting it.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum SessionStatus {
    Idle,
    InProgress,
    RequiresAction,
    Failed,
}

impl SessionStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::InProgress => "in_progress",
            Self::RequiresAction => "requires_action",
            Self::Failed => "failed",
        }
    }

    /// Project the durable session state plus the in-process facts.
    ///
    /// A current pending approval is `requires_action` regardless of the turn
    /// slot; otherwise an open turn is `in_progress` even while the row still
    /// says `running`. A failed row without an open turn is `failed` until a
    /// later turn recovers it. `creating`/`recovering`/`stopped` are not
    /// official states and project as `idle`.
    #[must_use]
    pub fn project(state: SessionState, turn_active: bool, requires_action: bool) -> Self {
        if matches!(
            state,
            SessionState::VaultStopUnconfirmed
                | SessionState::VaultOpening
                | SessionState::VaultMutating
        ) {
            Self::Failed
        } else if requires_action {
            Self::RequiresAction
        } else if turn_active || state == SessionState::Running {
            Self::InProgress
        } else if state == SessionState::Failed {
            Self::Failed
        } else {
            Self::Idle
        }
    }
}

/// Environment requested/allotted for a session.
///
/// `none` runs without a session workspace. `openai_hosted` reserves a sandbox
/// in the local sandbox service and injects its `workspace` MCP entry (S8a3a);
/// the sandbox is started lazily by the first real MCP request, not by the gateway.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum EnvironmentKind {
    None,
    #[serde(rename = "openai_hosted")]
    OpenAiHosted,
}

impl EnvironmentKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::OpenAiHosted => "openai_hosted",
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct EnvironmentRef {
    #[serde(rename = "type")]
    pub kind: EnvironmentKind,
    /// Official `EnvironmentResourceNone` has only `type`, so `none` omits the
    /// id. Hosted sessions still carry their logical environment id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
}

impl EnvironmentRef {
    #[must_use]
    pub fn none() -> Self {
        Self {
            kind: EnvironmentKind::None,
            id: None,
        }
    }

    /// Official `EnvironmentResourceNone` carries no id. Rows written before the
    /// `none` normalization stored the logical id; projection drops it instead
    /// of leaking a fabricated resource id.
    #[must_use]
    pub fn normalized(mut self) -> Self {
        if self.kind == EnvironmentKind::None {
            self.id = None;
        }
        self
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct TurnView {
    #[schema(required = true)]
    pub request_id: Option<String>,
    #[schema(required = true)]
    pub started_at: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum SandboxState {
    Cold,
    Starting,
    Ready,
    Stopped,
    Failed,
}

impl SandboxState {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cold => "cold",
            Self::Starting => "starting",
            Self::Ready => "ready",
            Self::Stopped => "stopped",
            Self::Failed => "failed",
        }
    }
}

/// 沙箱身份和工作区来自 `swarm_bindings`。仅 `sessions.retrieve` 从桥刷新
/// `state` 和 `runId`；持久投影（包括 `sessions.list`）仍返回 `state: null`
/// 和上次 reserve 的 `runId`，不访问桥。
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct SandboxView {
    pub logical_env_id: String,
    #[schema(required = true)]
    pub sandbox_id: Option<String>,
    #[schema(required = true)]
    pub run_id: Option<String>,
    #[schema(required = true)]
    pub state: Option<SandboxState>,
    #[schema(required = true)]
    pub workspace_path: Option<String>,
}

/// Official spending projection. Without a billing authority, the only
/// supported configuration is unlimited and recorded spend is unknown.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct SpendControl {
    #[schema(required = true)]
    pub consumed: Option<u64>,
    #[schema(required = true)]
    pub limit: Option<u64>,
}

/// Response body for `GET /sessions/{logicalId}` and the `session` SSE event.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct SessionView {
    pub id: String,
    pub object: String,
    pub logical_id: String,
    pub root_session_id: String,
    pub cwd: String,
    pub state: SessionState,
    /// Official SDK status; derived from `state` and the in-process turn slot.
    pub status: SessionStatus,
    pub turn: TurnView,
    pub last_item_seq: u64,
    /// Official `AgentSession.created_at`: Unix seconds, not the persisted
    /// RFC3339 column. The explicit name overrides `rename_all = "camelCase"`;
    /// the official SDK reads only the snake_case field.
    #[serde(rename = "created_at")]
    pub created_at: i64,
    /// Official `AgentSession.last_active_at`: Unix seconds, projected from the
    /// persisted RFC3339 `last_activity_at` column.
    #[serde(rename = "last_active_at")]
    pub last_active_at: i64,
    pub agent: SessionAgentResource,
    pub environment: EnvironmentRef,
    #[schema(required = true)]
    pub sandbox: Option<SandboxView>,
    /// Official `AgentSession.required_actions`.
    ///
    /// Only current (unsettled, unexpired, turn-matching) approvals appear; the
    /// same validity judgement feeds `sessions.retrieve`, SSE snapshots and
    /// `sessions.list`.
    #[serde(rename = "required_actions", default)]
    #[schema(required = true)]
    pub required_actions: Vec<Value>,
    /// 持久挂载的公开 Vault ID；不代表这些 Vault 仍存在。
    #[serde(rename = "vault_ids", default)]
    #[schema(required = true)]
    pub vault_ids: Vec<String>,
    /// Official `AgentSession.usage`: the session's aggregated turn usage on
    /// `sessions.retrieve`; `null` when no turn observed any usage, and on
    /// `sessions.list` (which does not scan turns).
    #[serde(default)]
    #[schema(required = true)]
    pub usage: Option<Value>,
    #[serde(rename = "spend_control", default)]
    #[schema(required = true)]
    pub spend_control: SpendControl,
    /// Official `AgentSession.error`; `null` while the session is not failed.
    #[serde(default)]
    #[schema(required = true)]
    pub error: Option<String>,
    /// Caller metadata, exactly as persisted. Never synthesized.
    pub metadata: BTreeMap<String, String>,
    /// Session-default prompt cache lifetime; `null` when the session has no
    /// configured value.
    ///
    /// The official `AgentSession.prompt_cache_options` spelling is snake_case,
    /// unlike the rest of this Swarm-defined projection; the official SDK reads
    /// only that name, so it overrides `rename_all = "camelCase"`.
    #[serde(rename = "prompt_cache_options")]
    #[schema(required = true)]
    pub prompt_cache_options: Option<PromptCacheOptions>,
}

/// Response body for `POST /sessions`: [`SessionView`] plus the `created` flag.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[derive(utoipa::ToSchema)]
pub struct CreateSessionResponse {
    #[serde(flatten)]
    pub session: SessionView,
    pub created: bool,
}

impl CreateSessionResponse {
    #[must_use]
    pub fn new(session: SessionView, created: bool) -> Self {
        Self { session, created }
    }
}
