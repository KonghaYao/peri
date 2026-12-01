//! Wire DTOs for the gateway responses.
//!
//! Field names follow `peri-swarm/src/domain/*.rs`; this crate never imports
//! the gateway. Unknown gateway fields are ignored.

use std::collections::BTreeMap;

use serde::Deserialize;
use serde_json::Value;

// ---------------------------------------------------------------------------
// DTOs
// ---------------------------------------------------------------------------

/// `AgentSession` projection returned by list/retrieve/create/update.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    /// Public logical id.
    pub id: String,
    /// Caller-facing session id.
    pub logical_id: String,
    /// Peri root session id.
    pub root_session_id: String,
    /// Working directory.
    pub cwd: String,
    /// Durable state (`creating`, `idle`, `running`, ...).
    pub state: String,
    /// Official status (`idle`, `in_progress`, `requires_action`, `failed`).
    pub status: String,
    /// Current turn facts.
    pub turn: SessionTurn,
    /// Highest persisted item sequence.
    pub last_item_seq: u64,
    /// Creation time in Unix seconds.
    #[serde(rename = "created_at")]
    pub created_at: i64,
    /// Last activity in Unix seconds.
    #[serde(rename = "last_active_at")]
    pub last_active_at: i64,
    /// Agent configuration.
    pub agent: SessionAgent,
    /// Requested/allotted environment.
    pub environment: SessionEnvironment,
    /// Bound sandbox, when the gateway reports one.
    #[serde(default)]
    pub sandbox: Option<Value>,
    /// Pending approval requests, in the official `required_actions` shape.
    #[serde(rename = "required_actions", default)]
    pub required_actions: Vec<Value>,
    /// Vault ids. The gateway exposes no vaults, so this is normally empty.
    #[serde(rename = "vault_ids", default)]
    pub vault_ids: Vec<String>,
    /// Usage totals, when known.
    #[serde(default)]
    pub usage: Option<Value>,
    /// Customer-safe failure description while failed.
    #[serde(default)]
    pub error: Option<String>,
    /// Caller metadata exactly as persisted.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Session-default prompt cache lifetime.
    #[serde(rename = "prompt_cache_options", default)]
    pub prompt_cache_options: Option<PromptCacheOptions>,
}

/// Current turn information embedded in [`Session`].
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTurn {
    /// Request id of the active turn.
    #[serde(default)]
    pub request_id: Option<String>,
    /// Turn start timestamp.
    #[serde(default)]
    pub started_at: Option<String>,
}

/// Agent section of [`Session`].
#[derive(Clone, Debug, Default, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAgent {
    /// Model name.
    #[serde(default)]
    pub model: Option<String>,
    /// Instructions text.
    #[serde(default)]
    pub instructions: Option<String>,
}

/// Environment section of [`Session`].
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEnvironment {
    /// `none` or `openai_hosted`.
    #[serde(rename = "type")]
    pub kind: String,
    /// Logical environment id (`none` omits it).
    #[serde(default)]
    pub id: Option<String>,
}

/// Session-default prompt cache lifetime.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct PromptCacheOptions {
    /// `30m` or `12h`.
    pub ttl: String,
}

/// One `CursorPage<AgentSession>` page.
///
/// The gateway serializes both `has_more` and `hasMore` on the same page, so a
/// plain serde alias would reject the second spelling as a duplicate field.
/// The raw shape accepts both and prefers the camelCase value.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(from = "SessionPageFields")]
pub struct SessionPage {
    /// Object discriminator.
    pub object: Option<String>,
    /// Sessions in gateway order (`logical_id` desc).
    pub data: Vec<Session>,
    /// Whether more sessions exist.
    pub has_more: bool,
    /// Cursor for the next page.
    pub next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct SessionPageFields {
    #[serde(default)]
    object: Option<String>,
    #[serde(default)]
    data: Vec<Session>,
    #[serde(default, rename = "has_more")]
    has_more_snake: Option<bool>,
    #[serde(default, rename = "hasMore")]
    has_more_camel: Option<bool>,
    #[serde(default, rename = "next_cursor")]
    next_cursor_snake: Option<String>,
    #[serde(default, rename = "nextCursor")]
    next_cursor_camel: Option<String>,
}

impl From<SessionPageFields> for SessionPage {
    fn from(fields: SessionPageFields) -> Self {
        Self {
            object: fields.object,
            data: fields.data,
            has_more: fields
                .has_more_camel
                .or(fields.has_more_snake)
                .unwrap_or(false),
            next_cursor: fields.next_cursor_camel.or(fields.next_cursor_snake),
        }
    }
}

/// One canonical turn (`TurnsAPI.Turn`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Turn {
    /// Turn id.
    pub id: String,
    /// `queued`, `in_progress`, `waiting`, `completed`, `failed`, `cancelled`.
    pub status: String,
    /// Creation time in Unix seconds.
    #[serde(rename = "created_at")]
    pub created_at: i64,
    /// Start time in Unix seconds.
    #[serde(default, rename = "started_at")]
    pub started_at: Option<i64>,
    /// Completion time in Unix seconds.
    #[serde(default, rename = "completed_at")]
    pub completed_at: Option<i64>,
    /// Customer-safe failure description.
    #[serde(default)]
    pub error: Option<Value>,
    /// Usage totals, when known.
    #[serde(default)]
    pub usage: Option<Value>,
}

/// One `CursorPage<Turn>` page.
///
/// Like [`SessionPage`], the gateway emits both `has_more` and `hasMore`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(from = "TurnsFields")]
pub struct Turns {
    /// Object discriminator.
    pub object: Option<String>,
    /// Turns in gateway order.
    pub data: Vec<Turn>,
    /// Whether more turns exist.
    pub has_more: bool,
    /// Cursor for the next page.
    pub next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct TurnsFields {
    #[serde(default)]
    object: Option<String>,
    #[serde(default)]
    data: Vec<Turn>,
    #[serde(default, rename = "has_more")]
    has_more_snake: Option<bool>,
    #[serde(default, rename = "hasMore")]
    has_more_camel: Option<bool>,
    #[serde(default, rename = "next_cursor")]
    next_cursor_snake: Option<String>,
    #[serde(default, rename = "nextCursor")]
    next_cursor_camel: Option<String>,
}

impl From<TurnsFields> for Turns {
    fn from(fields: TurnsFields) -> Self {
        Self {
            object: fields.object,
            data: fields.data,
            has_more: fields
                .has_more_camel
                .or(fields.has_more_snake)
                .unwrap_or(false),
            next_cursor: fields.next_cursor_camel.or(fields.next_cursor_snake),
        }
    }
}

/// One item page.
///
/// `items` keeps the raw persisted rows and `data` the official projection.
/// Both stay raw values: the dashboard renders the official item shapes
/// without redefining them from a partial guess. Both `has_more` spellings are
/// accepted because the gateway serializes both.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(from = "ItemsPageFields")]
pub struct ItemsPage {
    /// Object discriminator.
    pub object: Option<String>,
    /// Raw persisted item rows.
    pub items: Vec<Value>,
    /// Official item projection.
    pub data: Vec<Value>,
    /// Cursor for the next page. The gateway emits the maximum `seq` as a
    /// number; strings are accepted for the official item-id spelling.
    pub next_cursor: Option<Value>,
    /// Whether more items exist.
    pub has_more: bool,
    /// Page order (`asc` or `desc`).
    pub order: Option<String>,
    /// Highest item sequence in the page.
    pub last_item_seq: Option<u64>,
}

#[derive(Deserialize)]
struct ItemsPageFields {
    #[serde(default)]
    object: Option<String>,
    #[serde(default)]
    items: Vec<Value>,
    #[serde(default)]
    data: Vec<Value>,
    #[serde(default, rename = "next_cursor")]
    next_cursor_snake: Option<Value>,
    #[serde(default, rename = "nextCursor")]
    next_cursor_camel: Option<Value>,
    #[serde(default, rename = "has_more")]
    has_more_snake: Option<bool>,
    #[serde(default, rename = "hasMore")]
    has_more_camel: Option<bool>,
    #[serde(default)]
    order: Option<String>,
    #[serde(default, rename = "last_item_seq")]
    last_item_seq_snake: Option<u64>,
    #[serde(default, rename = "lastItemSeq")]
    last_item_seq_camel: Option<u64>,
}

impl From<ItemsPageFields> for ItemsPage {
    fn from(fields: ItemsPageFields) -> Self {
        Self {
            object: fields.object,
            items: fields.items,
            data: fields.data,
            next_cursor: fields.next_cursor_camel.or(fields.next_cursor_snake),
            has_more: fields
                .has_more_camel
                .or(fields.has_more_snake)
                .unwrap_or(false),
            order: fields.order,
            last_item_seq: fields.last_item_seq_camel.or(fields.last_item_seq_snake),
        }
    }
}

impl ItemsPage {
    /// Render [`Self::next_cursor`] as the query value accepted by `after`.
    #[must_use]
    pub fn next_cursor_text(&self) -> Option<String> {
        match self.next_cursor.as_ref()? {
            Value::String(text) => Some(text.clone()),
            Value::Number(number) => Some(number.to_string()),
            _ => None,
        }
    }
}

/// `POST /v1/agents/sessions` response.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CreatedSession {
    /// The created or attached session.
    #[serde(flatten)]
    pub session: Session,
    /// Whether this call created a new session (`false` on attach).
    #[serde(default)]
    pub created: bool,
}

/// `GET /healthz` response.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Health {
    /// Gateway liveness marker.
    #[serde(default)]
    pub status: String,
}

/// `GET /v1/agents/metrics` response.
///
/// Only sessions with at least one usage-carrying turn appear; token fields the
/// gateway did not report stay `None` so the UI can render an em dash instead
/// of a fabricated zero.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AgentMetrics {
    /// Window start, Unix microseconds.
    #[serde(default)]
    pub start_time: i64,
    /// Window end, Unix microseconds.
    #[serde(default)]
    pub end_time: i64,
    /// Sessions newest-first; at most the requested limit.
    #[serde(default)]
    pub sessions: Vec<AgentMetricsSession>,
    /// Totals over the scanned window.
    pub totals: AgentMetricsTotals,
    /// The window held more rows than one scan reads; totals cover the newest
    /// rows only.
    #[serde(default)]
    pub truncated: bool,
}

/// One session in the Agent-metrics response.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AgentMetricsSession {
    /// Public session id.
    pub session_id: String,
    /// Agent id (`root` in the current gateway).
    #[serde(default)]
    pub agent_id: String,
    /// Model name, when a turn reported one.
    #[serde(default)]
    pub model: Option<String>,
    /// Prompt input tokens.
    #[serde(default)]
    pub input_tokens: Option<u64>,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: Option<u64>,
    /// Prompt-cache read tokens.
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    /// Prompt-cache creation tokens.
    #[serde(default)]
    pub cache_creation_tokens: Option<u64>,
    /// Gateway-computed total tokens.
    #[serde(default)]
    pub total_tokens: Option<u64>,
    /// Turns that reported usage.
    #[serde(default)]
    pub turns: u64,
    /// LLM calls.
    #[serde(default)]
    pub calls: u64,
    /// Last activity, RFC3339.
    #[serde(default)]
    pub last_active_at: String,
}

/// Totals section of the Agent-metrics response.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct AgentMetricsTotals {
    /// Prompt input tokens.
    #[serde(default)]
    pub input_tokens: Option<u64>,
    /// Output tokens.
    #[serde(default)]
    pub output_tokens: Option<u64>,
    /// Prompt-cache read tokens.
    #[serde(default)]
    pub cache_read_tokens: Option<u64>,
    /// Prompt-cache creation tokens.
    #[serde(default)]
    pub cache_creation_tokens: Option<u64>,
    /// Gateway-computed total tokens.
    #[serde(default)]
    pub total_tokens: Option<u64>,
    /// Turns that reported usage.
    #[serde(default)]
    pub turns: u64,
    /// LLM calls.
    #[serde(default)]
    pub calls: u64,
    /// Model of the latest usage fact, when reported.
    #[serde(default)]
    pub model: Option<String>,
}

// ---------------------------------------------------------------------------
// Vaults (read-only projection)
// ---------------------------------------------------------------------------

/// One public Vault projection (`GET /v1/vaults`).
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct Vault {
    /// Opaque `vault_…` id.
    pub id: String,
    /// Always `vault`.
    pub object: String,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Caller-facing name; `null` when unset.
    #[serde(default)]
    pub name: Option<String>,
    /// Caller metadata exactly as persisted.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

/// One public credential projection.
///
/// The gateway never returns `secret_value` or any other secret material, so
/// this DTO deliberately has no field for it.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct VaultCredential {
    /// Opaque `cred_…` id.
    pub id: String,
    /// Always `vault.credential`.
    pub object: String,
    /// Owning vault id.
    pub vault_id: String,
    /// Creation time in Unix seconds.
    pub created_at: i64,
    /// Last rotation or metadata update in Unix seconds.
    pub updated_at: i64,
    /// Caller-facing name.
    pub name: String,
    /// Caller metadata exactly as persisted.
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
    /// Public auth projection.
    pub auth: CredentialAuth,
}

/// Public `auth` union.
///
/// Only `environment_variable` exists in this release; the deferred
/// `static_bearer` / `mcp_oauth` types are fixed `422` server-side and are never
/// stored or projected.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CredentialAuth {
    /// Environment-variable credential.
    EnvironmentVariable {
        /// Environment variable name.
        secret_name: String,
        /// Where the proxy may inject it.
        networking: Networking,
    },
}

/// `auth.networking` union.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Networking {
    /// Exact-host allowlist.
    Limited {
        /// Lowercase hostnames without scheme, port or wildcard.
        allowed_hosts: Vec<String>,
    },
    /// Any destination allowed by the environment's restricted allowlist.
    Unrestricted,
}

/// One `{object:"list",data,…}` Vault page.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct VaultPage {
    /// Object discriminator (`list`).
    #[serde(default)]
    pub object: Option<String>,
    /// Vaults in gateway order.
    #[serde(default)]
    pub data: Vec<Vault>,
    /// First id in the page; `null` for an empty page.
    #[serde(default)]
    pub first_id: Option<String>,
    /// Last id in the page; also the `after` cursor for the next page.
    #[serde(default)]
    pub last_id: Option<String>,
    /// Whether more rows exist.
    #[serde(default)]
    pub has_more: bool,
}

/// One `{object:"list",data,…}` credential page.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct CredentialPage {
    /// Object discriminator (`list`).
    #[serde(default)]
    pub object: Option<String>,
    /// Credentials in gateway order.
    #[serde(default)]
    pub data: Vec<VaultCredential>,
    /// First id in the page; `null` for an empty page.
    #[serde(default)]
    pub first_id: Option<String>,
    /// Last id in the page; also the `after` cursor for the next page.
    #[serde(default)]
    pub last_id: Option<String>,
    /// Whether more rows exist.
    #[serde(default)]
    pub has_more: bool,
}

/// `POST /events` acceptance receipt.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InputReceipt {
    /// Idempotency/input id used for this submission.
    pub input_id: String,
    /// Always `true` for `202 Accepted`.
    pub accepted: bool,
    /// `inserted`, `existing` or `conflict`.
    pub disposition: String,
    /// `turn` or `steer`.
    pub mode: String,
    /// Highest item sequence at acceptance.
    pub last_item_seq: u64,
}

/// `POST /events` approval answer receipt.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ApprovalReceipt {
    /// Pending approval that was settled.
    pub request_id: String,
    /// `approve`, `deny` or `cancel`; `null` when nothing was decided.
    #[serde(default)]
    pub decision: Option<String>,
    /// Settlement reason.
    pub reason: String,
    /// Idempotency/input id of the answer, when supplied.
    #[serde(default)]
    pub input_id: Option<String>,
    /// `applied` or `duplicate`.
    pub disposition: String,
}

/// Gateway error body: `{ "error": { "code", "message", "details" } }`.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ErrorEnvelope {
    /// The nested error object.
    pub error: ErrorBody,
}

/// Nested gateway error object.
#[derive(Clone, Debug, PartialEq, Deserialize)]
pub struct ErrorBody {
    /// Stable machine-readable code.
    pub code: String,
    /// Repository-controlled message.
    pub message: String,
    /// Structured field details.
    #[serde(default)]
    pub details: Value,
}
