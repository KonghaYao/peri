use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Stable machine-readable error codes exposed by the Swarm HTTP contract.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Unauthorized,
    UnsupportedBeta,
    UnsupportedContract,
    UnknownField,
    InvalidRequest,
    InvalidQuery,
    InvalidContentType,
    RequestTooLarge,
    InvalidLogicalId,
    CwdNotFound,
    CwdNotNormalizable,
    ModelNotSupported,
    IdentityConflict,
    InvalidInput,
    EmptyInput,
    UnknownAgent,
    TurnInProgress,
    InputConflict,
    QueueUnavailable,
    CancelRedeliveryFailed,
    SessionCreationPending,
    UpstreamUnavailable,
    SessionConflict,
    CapabilityUnavailable,
    AgentError,
    CursorTooOld,
    ConflictingCursor,
    ItemsScanLimit,
    McpModeUnsupported,
    UnsupportedEnvironment,
    UnsupportedEnvironmentField,
    UnknownEnvironment,
    EnvironmentInUse,
    SandboxBridgeUnavailable,
    UnsupportedTool,
    SeqConflict,
    UnknownRequiredAction,
    RequiredActionSettled,
    RequiredActionSettlementFailed,
    /// The caller named a profile alias this gateway does not configure.
    ModelNotFound,
    /// The OpenAI-compatible passthrough routes are not enabled here.
    PassthroughDisabled,
    /// The model gateway is rate limiting the deployment.
    RateLimited,
    // Vault REST 契约。未知代码不在旧信封里出现；Vault 投影只输出这些固定值。
    UnknownVault,
    UnknownCredential,
    UnknownSession,
    UnsupportedCredentialAuth,
    VaultQuotaExceeded,
    VaultsDisabled,
    VaultKeyUnavailable,
    VaultCredentialUnavailable,
    VaultSnapshotUnavailable,
    VaultStorageUnavailable,
    VaultRequiresHostedEnvironment,
    VaultNetworkUnsupported,
    VaultHostNotAllowed,
    VaultSecretNameConflict,
    VaultEnvironmentInUse,
    VaultRuntimeUnavailable,
    VaultSandboxStartFailed,
    MethodNotAllowed,
    BodyTooLarge,
    QueryTooLarge,
    UnsupportedMediaType,
    // Agents registry / environment templates / automations (schema v3).
    UnknownEnvironmentTemplate,
    UnknownAutomation,
    UnknownAutomationInvocation,
    AgentInUse,
    AutomationStateConflict,
    AutomationsDisabled,
    RegistryUnavailable,
    InvalidCronExpression,
    InvalidTimezone,
}

impl ErrorCode {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unauthorized => "unauthorized",
            Self::UnsupportedBeta => "unsupported_beta",
            Self::UnsupportedContract => "unsupported_contract",
            Self::UnknownField => "unknown_field",
            Self::InvalidRequest => "invalid_request",
            Self::InvalidQuery => "invalid_query",
            Self::InvalidContentType => "invalid_content_type",
            Self::RequestTooLarge => "request_too_large",
            Self::InvalidLogicalId => "invalid_logical_id",
            Self::CwdNotFound => "cwd_not_found",
            Self::CwdNotNormalizable => "cwd_not_normalizable",
            Self::ModelNotSupported => "model_not_supported",
            Self::IdentityConflict => "identity_conflict",
            Self::InvalidInput => "invalid_input",
            Self::EmptyInput => "empty_input",
            Self::UnknownAgent => "unknown_agent",
            Self::TurnInProgress => "turn_in_progress",
            Self::InputConflict => "input_conflict",
            Self::QueueUnavailable => "queue_unavailable",
            Self::CancelRedeliveryFailed => "cancel_redelivery_failed",
            Self::SessionCreationPending => "session_creation_pending",
            Self::UpstreamUnavailable => "upstream_unavailable",
            Self::SessionConflict => "session_conflict",
            Self::CapabilityUnavailable => "capability_unavailable",
            Self::AgentError => "agent_error",
            Self::CursorTooOld => "cursor_too_old",
            Self::ConflictingCursor => "conflicting_cursor",
            Self::ItemsScanLimit => "items_scan_limit",
            Self::McpModeUnsupported => "mcp_mode_unsupported",
            Self::UnsupportedEnvironment => "unsupported_environment",
            Self::UnsupportedEnvironmentField => "unsupported_environment_field",
            Self::UnknownEnvironment => "unknown_environment",
            Self::EnvironmentInUse => "environment_in_use",
            Self::SandboxBridgeUnavailable => "sandbox_bridge_unavailable",
            Self::UnsupportedTool => "unsupported_tool",
            Self::SeqConflict => "seq_conflict",
            Self::UnknownRequiredAction => "unknown_required_action",
            Self::RequiredActionSettled => "required_action_settled",
            Self::RequiredActionSettlementFailed => "required_action_settlement_failed",
            Self::ModelNotFound => "model_not_found",
            Self::PassthroughDisabled => "passthrough_disabled",
            Self::RateLimited => "rate_limited",
            Self::UnknownVault => "unknown_vault",
            Self::UnknownCredential => "unknown_credential",
            Self::UnknownSession => "unknown_session",
            Self::UnsupportedCredentialAuth => "unsupported_credential_auth",
            Self::VaultQuotaExceeded => "vault_quota_exceeded",
            Self::VaultsDisabled => "vaults_disabled",
            Self::VaultKeyUnavailable => "vault_key_unavailable",
            Self::VaultCredentialUnavailable => "vault_credential_unavailable",
            Self::VaultSnapshotUnavailable => "vault_snapshot_unavailable",
            Self::VaultStorageUnavailable => "vault_storage_unavailable",
            Self::VaultRequiresHostedEnvironment => "vault_requires_hosted_environment",
            Self::VaultNetworkUnsupported => "vault_network_unsupported",
            Self::VaultHostNotAllowed => "vault_host_not_allowed",
            Self::VaultSecretNameConflict => "vault_secret_name_conflict",
            Self::VaultEnvironmentInUse => "vault_environment_in_use",
            Self::VaultRuntimeUnavailable => "vault_runtime_unavailable",
            Self::VaultSandboxStartFailed => "vault_sandbox_start_failed",
            Self::MethodNotAllowed => "method_not_allowed",
            Self::BodyTooLarge => "body_too_large",
            Self::QueryTooLarge => "query_too_large",
            Self::UnsupportedMediaType => "unsupported_media_type",
            Self::UnknownEnvironmentTemplate => "unknown_environment_template",
            Self::UnknownAutomation => "unknown_automation",
            Self::UnknownAutomationInvocation => "unknown_automation_invocation",
            Self::AgentInUse => "agent_in_use",
            Self::AutomationStateConflict => "automation_state_conflict",
            Self::AutomationsDisabled => "automations_disabled",
            Self::RegistryUnavailable => "registry_unavailable",
            Self::InvalidCronExpression => "invalid_cron_expression",
            Self::InvalidTimezone => "invalid_timezone",
        }
    }
}

/// Transport-neutral status class; [`crate::http`] maps it to an HTTP status.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    BadRequest,
    Unauthorized,
    NotFound,
    Conflict,
    MethodNotAllowed,
    PayloadTooLarge,
    UriTooLong,
    UnsupportedMediaType,
    Unprocessable,
    NotImplemented,
    Unavailable,
    BadGateway,
    TooManyRequests,
}

/// One Swarm failure. Messages are repository-controlled and never echo credentials.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{message}")]
pub struct SwarmError {
    kind: ErrorKind,
    code: ErrorCode,
    message: String,
    details: Value,
}

impl SwarmError {
    #[must_use]
    pub fn new(kind: ErrorKind, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            kind,
            code,
            message: message.into(),
            details: Value::Null,
        }
    }

    #[must_use]
    pub fn with_details(mut self, details: Value) -> Self {
        self.details = details;
        self
    }

    #[must_use]
    pub fn kind(&self) -> ErrorKind {
        self.kind
    }

    #[must_use]
    pub fn code(&self) -> ErrorCode {
        self.code
    }

    #[must_use]
    pub fn message(&self) -> &str {
        &self.message
    }

    #[must_use]
    pub fn details(&self) -> &Value {
        &self.details
    }

    #[must_use]
    pub fn unauthorized() -> Self {
        Self::new(
            ErrorKind::Unauthorized,
            ErrorCode::Unauthorized,
            "missing or invalid deployment API key",
        )
    }

    #[must_use]
    pub fn unsupported_beta() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::UnsupportedBeta,
            "OpenAI-Beta must be agents=v1",
        )
    }

    #[must_use]
    pub fn unsupported_contract(value: &str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::UnsupportedContract,
            "x-peri-swarm-expect must be `1`",
        )
        .with_details(serde_json::json!({ "received": value, "supported": "1" }))
    }

    /// An official resource the gateway cannot map at all.
    ///
    /// The resource really does not exist here, so the status is `404`; the
    /// code is the existing `unsupported_contract` (this gateway does not
    /// implement that part of the official contract). Never used to hide a
    /// supported operation that failed.
    #[must_use]
    pub fn unsupported_resource(resource: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnsupportedContract,
            format!("official resource `{resource}` is not supported by this gateway"),
        )
        .with_details(serde_json::json!({ "resource": resource, "supported": false }))
    }

    #[must_use]
    pub fn invalid_logical_id(reason: &str) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidLogicalId,
            "logicalId must match ^[A-Za-z0-9_-]{1,128}$",
        )
        .with_details(serde_json::json!({ "field": "logicalId", "reason": reason }))
    }

    #[must_use]
    pub fn cwd_not_found() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::CwdNotFound,
            "cwd does not exist",
        )
        .with_details(serde_json::json!({ "field": "cwd" }))
    }

    #[must_use]
    pub fn cwd_not_normalizable(reason: &str) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::CwdNotNormalizable,
            "cwd cannot be normalized to an absolute directory",
        )
        .with_details(serde_json::json!({ "field": "cwd", "reason": reason }))
    }

    #[must_use]
    pub fn invalid_query(reason: impl Into<String>) -> Self {
        Self::new(ErrorKind::BadRequest, ErrorCode::InvalidQuery, reason)
    }

    #[must_use]
    pub fn invalid_input(message: &str) -> Self {
        Self::new(ErrorKind::BadRequest, ErrorCode::InvalidInput, message)
    }

    #[must_use]
    pub fn empty_input() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::EmptyInput,
            "text and attachments must not both be empty",
        )
    }

    #[must_use]
    pub fn unknown_agent(logical_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownAgent,
            "unknown agent session",
        )
        .with_details(serde_json::json!({ "logicalId": logical_id }))
    }

    #[must_use]
    pub fn turn_in_progress() -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::TurnInProgress,
            "a turn is already running; retry with mode=steer",
        )
        .with_details(serde_json::json!({ "suggest": "steer" }))
    }

    #[must_use]
    pub fn turn_in_progress_for_mutation(logical_id: &str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::TurnInProgress,
            "a turn is already running; cancel it before updating or deleting the session",
        )
        .with_details(serde_json::json!({
            "suggest": "cancel",
            "event": super::input::OFFICIAL_CANCEL_EVENT,
            "endpoint": format!("POST /v1/agents/sessions/{logical_id}/events"),
        }))
    }

    /// 409 for a mutation blocked while no admitted slot can be cancelled.
    ///
    /// This covers the recovery window and an open turn whose admitted slot is
    /// already gone: `session/cancel` would be an accepted no-op, so pointing
    /// the caller at cancel would be a false promise. In the recovery window
    /// the next input waits for the recovery terminal (and may ask the host to
    /// resume); outside it, a new user input does not start recovery and only
    /// gets `409 turn_in_progress` until the host writes the turn terminal.
    #[must_use]
    pub fn turn_in_progress_awaiting_recovery(logical_id: &str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::TurnInProgress,
            "a turn is still open without an admitted slot; wait for recovery before updating or deleting the session",
        )
        .with_details(serde_json::json!({
            "suggest": "retry_later",
            "reason": "recovery_pending",
            "endpoint": format!("POST /v1/agents/sessions/{logical_id}/events"),
        }))
    }

    #[must_use]
    pub fn turn_superseded() -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::TurnInProgress,
            "the admitted turn has ended; retry with the same inputId",
        )
    }

    #[must_use]
    pub fn input_conflict(input_id: &str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::InputConflict,
            "inputId was already accepted with a different payload",
        )
        .with_details(serde_json::json!({ "inputId": input_id }))
    }

    #[must_use]
    pub fn conflicting_cursor() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::ConflictingCursor,
            "afterSeq, after and Last-Event-ID disagree",
        )
    }

    #[must_use]
    pub fn items_scan_limit() -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::ItemsScanLimit,
            "item scan budget exhausted",
        )
    }

    #[must_use]
    pub fn unsupported_environment(kind: &str) -> Self {
        let received = match kind {
            "self_hosted" => Some("self_hosted"),
            "none with environment_id" => Some("none with environment_id"),
            _ => None,
        };
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedEnvironment,
            "environment type is outside this deployment's supported range",
        )
        .with_details(serde_json::json!({
            "field": "environment.type", "received": received, "supported": ["none", "openai_hosted"]
        }))
    }

    /// One create field this deployment cannot honor.
    ///
    /// The path is the official `environment.<field>` spelling so a caller can
    /// drop exactly that field. A non-empty value is a stated gap, not a
    /// silently ignored option.
    #[must_use]
    pub fn unsupported_environment_field(field: &str) -> Self {
        let path = format!("environment.{field}");
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedEnvironmentField,
            "environment field is not implemented by this deployment",
        )
        .with_details(serde_json::json!({
            "param": path,
            "field": format!("environment.{field}"),
            "supported": false,
        }))
    }

    /// 部署中没有该环境的绑定（未知或已删除）。
    #[must_use]
    pub fn unknown_environment(environment_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownEnvironment,
            "unknown hosted environment",
        )
        .with_details(serde_json::json!({
            "field": "environment_id",
            "received": environment_id,
        }))
    }

    /// 环境仍被 hosted session 引用，不能删除。
    #[must_use]
    pub fn environment_in_use(environment_id: &str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::EnvironmentInUse,
            "hosted environment is in use by a session",
        )
        .with_details(serde_json::json!({ "environment_id": environment_id }))
    }

    /// 环境存在绑定，但桥已经没有这个沙箱（文件面无 `error` 字段可投影）。
    ///
    /// 与 `missing_environment` 是同一事实（`sandbox_not_found`）；文件接口用
    /// `404` 表达「现在没有可读写的文件」，并在 details 保留调用方传入的 id。
    #[must_use]
    pub fn environment_files_missing(environment_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownEnvironment,
            "the hosted environment has no readable sandbox files",
        )
        .with_details(serde_json::json!({
            "field": "environment_id",
            "received": environment_id,
            "reason": "sandbox_not_found",
        }))
    }

    /// `environments.files.create` 的 `file_id` 变体需要 Files API。
    ///
    /// 本部署不实现 `/v1/files`，所以显式 `422` 而不是静默丢弃或 `400`：
    /// `details.resource` 指向整个资源，`details.field` 指向判别字段。
    #[must_use]
    pub fn environment_file_file_id_unsupported() -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedContract,
            "the Files API (`type: file_id`) is not supported by this gateway",
        )
        .with_details(serde_json::json!({
            "field": "type",
            "received": "file_id",
            "supported": ["inline"],
            "resource": "environments.files",
            "reason": "files_api_unavailable",
        }))
    }

    /// 内联文件解码后超过网关上限。
    #[must_use]
    pub fn environment_file_too_large(field: &str, limit: usize) -> Self {
        Self::new(
            ErrorKind::PayloadTooLarge,
            ErrorCode::RequestTooLarge,
            "environment file exceeds the deployment size limit",
        )
        .with_details(serde_json::json!({
            "field": field,
            "maxBytes": limit,
        }))
    }

    /// `environments.files.list` 的桥侧扫描预算（50,000 条目）超出。
    ///
    /// 与内联文件的 4 MiB 上限区分：list 的 413 不是“某个文件过大”，所以
    /// `details` 不带 `maxBytes`，用 `field:"page"` +
    /// `reason:"scan_budget_exceeded"` 指明这是分页扫描预算。
    #[must_use]
    pub fn environment_list_too_large() -> Self {
        Self::new(
            ErrorKind::PayloadTooLarge,
            ErrorCode::RequestTooLarge,
            "environment file listing exceeds the sandbox scan budget",
        )
        .with_details(serde_json::json!({
            "field": "page",
            "reason": "scan_budget_exceeded",
        }))
    }

    /// `sessions.update` 携带 `agent.instructions`。
    ///
    /// `instructions` 只由 `session/new` 准入并在创建时冻结
    /// （`ARC-EXTERNAL-INSTRUCTIONS-001`），运行中没有更新入口；任何形式
    /// （字符串、`null`、对象）都是同一条 `422`，`null` 也不表示清空。
    #[must_use]
    pub fn instructions_update_unsupported() -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedContract,
            "instructions are fixed when the session is created and cannot be updated",
        )
        .with_details(serde_json::json!({
            "field": "agent.instructions",
            "resource": "session.instructions",
            "supported": false,
            "reason": "frozen_at_session_create",
        }))
    }

    /// The sandbox service is required but no observation can be made.
    #[must_use]
    pub fn sandbox_bridge_unavailable(operation: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::SandboxBridgeUnavailable,
            "sandbox bridge is unavailable; the environment state cannot be observed",
        )
        .with_details(serde_json::json!({ "operation": operation }))
    }

    #[must_use]
    pub fn mcp_mode_unsupported() -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::McpModeUnsupported,
            "openai_hosted environments are not implemented by this deployment",
        )
    }

    /// A tool declaration outside the implemented range. S8a records MCP
    /// declarations only; other official tool types are a stated gap rather
    /// than a policy refusal (`design §5.1`).
    #[must_use]
    pub fn unsupported_tool(kind: &str, field: &str) -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedTool,
            "tool type is not implemented by this deployment; only `mcp` declarations are accepted",
        )
        .with_details(serde_json::json!({
            "field": field,
            "received": kind,
            "supported": ["mcp"],
        }))
    }

    /// An official MCP `transport.type` outside the implemented range. Only
    /// HTTP MCP servers can be executed by this deployment; `stdio` and any
    /// unknown type fail closed with the transport path instead of a
    /// misleading `server_url` report.
    #[must_use]
    pub fn unsupported_mcp_transport(transport: &str, field: &str) -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedTool,
            "MCP transport is not implemented by this deployment; only `http` is accepted",
        )
        .with_details(serde_json::json!({
            "field": field,
            "value": transport,
            "supported": ["http"],
        }))
    }

    /// The opaque approval id is unknown for this session: never issued here,
    /// issued by a previous actor generation, or addressed to another session.
    #[must_use]
    pub fn unknown_required_action(request_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownRequiredAction,
            "unknown or expired required action for this session",
        )
        .with_details(serde_json::json!({ "requestId": request_id }))
    }

    /// The approval was already settled (or can no longer be answered).
    ///
    /// `reason` is the persisted settlement fact (`answered`, `expired`,
    /// `turn_ended`, `actor_lost`), so a duplicate answer,
    /// a concurrent loser and a stale-generation answer stay distinguishable.
    /// A transport that closes while delivering is reported as the delivery
    /// failure itself (`502 upstream_unavailable` with `details.requestId`); it
    /// is not a settlement reason.
    #[must_use]
    pub fn required_action_settled(request_id: &str, reason: &str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::RequiredActionSettled,
            "required action is no longer answerable",
        )
        .with_details(serde_json::json!({ "requestId": request_id, "reason": reason }))
    }

    /// The settlement row could not be persisted.
    ///
    /// A success receipt must never describe an unpersisted settlement: the
    /// durable approval row would stay `pending` and a restart/replay could
    /// resurrect the action with the user's decision lost. The caller therefore
    /// gets a `5xx`; the in-memory pending fact (and the delivery claim) were
    /// not removed.
    #[must_use]
    pub fn required_action_settlement_failed(request_id: &str, operation: &'static str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::RequiredActionSettlementFailed,
            "approval settlement could not be persisted; the action was not settled",
        )
        .with_details(serde_json::json!({
            "requestId": request_id,
            "operation": operation,
        }))
    }

    #[must_use]
    pub fn queue_unavailable(operation: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::QueueUnavailable,
            "input queue is unavailable; the submission was not accepted",
        )
        .with_details(serde_json::json!({ "operation": operation }))
    }

    /// 503 for a cancel whose `session/cancel` never reached the host.
    ///
    /// No receipt is written for it, so the same `inputId` may be accepted
    /// again; the wording must not claim the cancellation was accepted.
    #[must_use]
    pub fn cancel_not_delivered(operation: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::QueueUnavailable,
            "the cancellation was not delivered; no receipt was written, retry with the same inputId",
        )
        .with_details(serde_json::json!({ "operation": operation }))
    }

    /// 503 for a same-key cancel replay whose re-delivery failed.
    ///
    /// The receipt already exists (`disposition=existing`), so the
    /// “no receipt was written” wording would describe the opposite fact: the
    /// turn may still be running and the same key can be retried.
    #[must_use]
    pub fn cancel_redelivery_failed(operation: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::CancelRedeliveryFailed,
            "the cancellation receipt already exists, but this redelivery did not reach the host; retry with the same inputId",
        )
        .with_details(serde_json::json!({ "operation": operation, "receipt": "accepted" }))
    }

    #[must_use]
    pub fn upstream_unavailable(operation: &str) -> Self {
        Self::new(
            ErrorKind::BadGateway,
            ErrorCode::UpstreamUnavailable,
            "swarm upstream is unavailable",
        )
        .with_details(serde_json::json!({ "operation": operation }))
    }

    /// 503 for an event subscription the caller can safely retry later.
    ///
    /// Unlike [`Self::upstream_unavailable`] (a `502` for a failed upstream
    /// call), the subscription was never handed out: no stream headers were
    /// sent, so the caller may retry the same create/attach request.
    #[must_use]
    pub fn subscription_unavailable(operation: &str, reason: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::UpstreamUnavailable,
            "the event subscription could not be opened; retry after the session settles",
        )
        .with_details(serde_json::json!({ "operation": operation, "reason": reason }))
    }

    /// 503 when a session holds its maximum number of live subscriptions (D4).
    ///
    /// The budget is per session and per layer, separate from the engine's
    /// live-callback start limit.
    #[must_use]
    pub fn subscription_budget_exhausted() -> Self {
        Self::subscription_unavailable("open_subscription", "subscription_budget_exhausted")
    }

    /// The caller named a profile alias outside the configured set.
    ///
    /// Only the caller-supplied alias is echoed; upstream route names never
    /// appear in a client-visible error.
    #[must_use]
    pub fn model_not_found(alias: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::ModelNotFound,
            "model is not configured on this gateway",
        )
        .with_details(serde_json::json!({ "model": alias }))
    }

    /// The OpenAI-compatible routes are registered but this deployment did not
    /// enable the passthrough (`PERI_SWARM_OPENAI_PASSTHROUGH`).
    #[must_use]
    pub fn passthrough_disabled() -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::PassthroughDisabled,
            "OpenAI-compatible passthrough is not enabled on this gateway",
        )
    }

    /// The model gateway asked the deployment to slow down. The HTTP layer
    /// copies the gateway's `Retry-After` header; no upstream body is relayed.
    #[must_use]
    pub fn rate_limited() -> Self {
        Self::new(
            ErrorKind::TooManyRequests,
            ErrorCode::RateLimited,
            "the model gateway is rate limited",
        )
    }

    /// A saved agent id this project does not hold (Agents registry).
    ///
    /// Distinct from [`Self::unknown_agent`], which addresses a session logical
    /// id: both use `404 unknown_agent` because the official SDK surfaces one
    /// code, but the message and `details.field` name the registry.
    #[must_use]
    pub fn unknown_saved_agent(agent_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownAgent,
            "unknown saved agent",
        )
        .with_details(serde_json::json!({ "field": "agent_id", "received": agent_id }))
    }

    /// A template id this project does not hold.
    #[must_use]
    pub fn unknown_environment_template(template_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownEnvironmentTemplate,
            "unknown environment template",
        )
        .with_details(serde_json::json!({
            "field": "environment_template_id",
            "received": template_id,
        }))
    }

    /// An automation still references this agent (`FK RESTRICT`).
    ///
    /// `automation_id`/`count` come from the store's reference read, so a
    /// client can go straight to the automation that blocks the delete
    /// (`plan §1.2`/`§3.2`).
    #[must_use]
    pub fn agent_in_use(agent_id: &str, automation_id: Option<&str>, count: u64) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::AgentInUse,
            "agent is referenced by an automation and cannot be deleted",
        )
        .with_details(serde_json::json!({
            "field": "agent_id",
            "received": agent_id,
            "referenced_by": "automation",
            "automation_id": automation_id,
            "count": count,
        }))
    }

    /// An automation id this deployment does not hold.
    #[must_use]
    pub fn unknown_automation(automation_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownAutomation,
            "unknown automation",
        )
        .with_details(serde_json::json!({
            "field": "automation_id",
            "received": automation_id,
        }))
    }

    /// An invocation that does not exist under the addressed automation.
    ///
    /// The official retrieve scopes the invocation to its automation, so an id
    /// of another automation is indistinguishable from an unknown id.
    #[must_use]
    pub fn unknown_automation_invocation(automation_id: &str, invocation_id: &str) -> Self {
        Self::new(
            ErrorKind::NotFound,
            ErrorCode::UnknownAutomationInvocation,
            "unknown automation invocation",
        )
        .with_details(serde_json::json!({
            "field": "invocation_id",
            "received": invocation_id,
            "automation_id": automation_id,
        }))
    }

    /// The automation state cannot take the requested transition.
    ///
    /// Pause/resume and schedule fields are rejected for a completed one-time
    /// automation; the id names the row and `operation` the refused write.
    #[must_use]
    pub fn automation_state_conflict(automation_id: &str, operation: &'static str) -> Self {
        Self::new(
            ErrorKind::Conflict,
            ErrorCode::AutomationStateConflict,
            "automation is completed and no longer accepts this operation",
        )
        .with_details(serde_json::json!({
            "field": "status",
            "automation_id": automation_id,
            "operation": operation,
        }))
    }

    /// The deployment switch `PERI_SWARM_AUTOMATIONS_ENABLED` is off.
    ///
    /// The routes stay registered so the refusal is stated, not a `404` that
    /// hides a disabled feature; no scheduler task is spawned.
    #[must_use]
    pub fn automations_disabled() -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::AutomationsDisabled,
            "automations are not enabled on this gateway",
        )
        .with_details(serde_json::json!({
            "variable": "PERI_SWARM_AUTOMATIONS_ENABLED",
            "enabled": false,
        }))
    }

    /// A cron expression outside the strict five-field dialect.
    #[must_use]
    pub fn invalid_cron_expression(reason: &str) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidCronExpression,
            "expression is not a valid five-field cron schedule",
        )
        .with_details(serde_json::json!({ "field": "expression", "reason": reason }))
    }

    /// A timezone that is not an IANA zone name.
    #[must_use]
    pub fn invalid_timezone(timezone: &str) -> Self {
        Self::new(
            ErrorKind::BadRequest,
            ErrorCode::InvalidTimezone,
            "timezone must be an IANA time zone name",
        )
        .with_details(serde_json::json!({
            "field": "timezone",
            "received": timezone,
        }))
    }

    /// One hosted-environment field an automation target cannot carry.
    ///
    /// The path is relative to the automation target so a caller can drop
    /// exactly that override; the nested template fields live inside
    /// `target.environment`.
    #[must_use]
    pub fn unsupported_automation_environment_field(field: &str) -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedEnvironmentField,
            "environment field is not implemented for an automation target",
        )
        .with_details(serde_json::json!({
            "param": format!("target.environment.{field}"),
            "supported": false,
        }))
    }

    /// The Agents registry (Agents/templates/automations) is not usable.
    ///
    /// Returned when the process did not attach the registry or the state store
    /// failed; it never degrades into an empty list or a fabricated row.
    #[must_use]
    pub fn registry_unavailable(operation: &str) -> Self {
        Self::new(
            ErrorKind::Unavailable,
            ErrorCode::RegistryUnavailable,
            "the agents registry is unavailable",
        )
        .with_details(serde_json::json!({ "operation": operation }))
    }

    /// One official field this deployment cannot honour at application time.
    ///
    /// `param` is the fixed path inside the resource (for example
    /// `target.agent.service_tier`); the caller can drop exactly that field.
    /// The status is `422`: the request is well-formed but not executable here.
    #[must_use]
    pub fn unsupported_contract_field(param: &str, reason: &'static str) -> Self {
        Self::new(
            ErrorKind::Unprocessable,
            ErrorCode::UnsupportedContract,
            "field is not supported by this deployment",
        )
        .with_details(serde_json::json!({
            "param": param,
            "supported": false,
            "reason": reason,
        }))
    }

    /// Map an ACP JSON-RPC error code to the HTTP contract (`design §2.7`).
    ///
    /// The upstream message is deliberately dropped: it may embed credentials or
    /// provider payloads. Turn-level SSE errors carry the ACP message separately.
    #[must_use]
    pub fn from_acp_error(code: i64) -> Self {
        let details = serde_json::json!({ "acpCode": code });
        match code {
            -32010 => Self::new(
                ErrorKind::Conflict,
                ErrorCode::SessionConflict,
                "agent session is busy or already exists",
            )
            .with_details(details),
            -32601 => Self::new(
                ErrorKind::Unavailable,
                ErrorCode::CapabilityUnavailable,
                "agent capability is not negotiated",
            )
            .with_details(details),
            -32602 => Self::new(
                ErrorKind::BadRequest,
                ErrorCode::InvalidInput,
                "agent rejected the request parameters",
            )
            .with_details(details),
            _ => Self::new(
                ErrorKind::BadGateway,
                ErrorCode::AgentError,
                "agent returned an error",
            )
            .with_details(details),
        }
    }
}

#[cfg(test)]
#[path = "error_test.rs"]
mod tests;
