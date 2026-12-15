//! OpenAPI request and envelope schemas for sessions, environments, events
//! and the OpenAI-compatible passthrough.
//!
//! Request models mirror the wire contracts parsed by `http/request/*.rs`.
//! Fields whose validation lives in resolvers are documented with their
//! accepted shapes; unknown fields are rejected unless noted.

use std::collections::BTreeMap;

use serde_json::Value;
use utoipa::ToSchema;

use crate::domain::official_item::OfficialSessionItem;
use crate::domain::{
    ContentBlock, ItemOrder, ItemView, OfficialSubagent, OfficialTurn, PromptCacheOptions,
    SessionView,
};

/// `POST /v1/agents/sessions` body.
#[derive(ToSchema)]
pub struct CreateSessionRequest {
    /// Stable public identity `^[A-Za-z0-9_-]{1,128}$`. Omitted derives from
    /// `Idempotency-Key` or a generated `agent-<uuidv7>`.
    #[serde(rename = "logicalId")]
    pub logical_id: Option<String>,
    /// Absolute workspace directory; omitted resolves under the deployment
    /// workspace root.
    pub cwd: Option<String>,
    /// Legacy flat instructions (string, max 64 KiB).
    pub instructions: Option<String>,
    /// Legacy flat model alias (string, max 256 bytes).
    pub model: Option<String>,
    /// Legacy flat MCP tool declarations; must agree with `agent.tools` when
    /// both are supplied.
    pub tools: Option<Vec<McpToolRequest>>,
    /// Inline agent overrides, scoped by `agent_id` when that selector is set.
    pub agent: Option<SessionAgentConfigRequest>,
    /// Saved-agent selector (1..=64 characters).
    pub agent_id: Option<String>,
    /// Initial user input: a string, text blocks, or one official user
    /// message. Validated to at most 1 MiB.
    pub input: Option<CreateSessionInput>,
    /// Environment request; `none` (default) or `openai_hosted`.
    pub environment: Option<SessionEnvironmentRequest>,
    /// Vault ids to mount; `null` clears. Requires `OpenAI-Beta: agents=v1`.
    pub vault_ids: Option<Vec<String>>,
    /// Caller metadata, at most 16 string pairs.
    pub metadata: Option<BTreeMap<String, String>>,
    /// Prompt cache lifetime; `null` clears, `{}` selects `30m`.
    #[serde(rename = "prompt_cache_options")]
    pub prompt_cache_options: Option<PromptCacheOptions>,
    /// Return a `text/event-stream` response; default false.
    #[schema(required = false)]
    pub stream: bool,
    /// Streaming options; only allowed when `stream` is true.
    pub stream_options: Option<StreamOptionsRequest>,
    /// Only `"none"` is accepted.
    pub review: Option<ReviewMode>,
    /// Billing projection; only `{"limit":null}` is accepted.
    pub spend_control: Option<SpendControlRequest>,
    /// Not supported: any value returns 422.
    pub access_programs: Option<Vec<String>>,
}

/// Streaming options accepted by `POST /v1/agents/sessions`.
#[derive(ToSchema)]
pub struct StreamOptionsRequest {
    /// Add connection-local `obfuscation` padding to official frames (default true).
    #[schema(required = false)]
    pub include_obfuscation: bool,
}

/// Single supported review value.
#[derive(ToSchema)]
pub enum ReviewMode {
    #[serde(rename = "none")]
    None,
}

/// Unlimited spend-control projection.
#[derive(ToSchema)]
pub struct SpendControlRequest {
    /// Must be `null`; positive limits return 422.
    pub limit: Option<u64>,
}

/// Inline session agent configuration (`SessionAgentConfigParam`).
#[derive(ToSchema)]
pub struct SessionAgentConfigRequest {
    /// Official model alias; explicit `null` is rejected.
    pub model: Option<String>,
    pub instructions: Option<String>,
    pub tools: Option<Vec<McpToolRequest>>,
    pub reasoning: Option<Value>,
    pub service_tier: Option<Value>,
    pub text: Option<Value>,
    pub multi_agent: Option<Value>,
    pub compaction: Option<Value>,
    pub experimental: Option<Value>,
}

/// One caller-declared MCP tool (`type: "mcp"`).
#[derive(ToSchema)]
pub struct McpToolRequest {
    #[serde(rename = "type")]
    pub kind: McpToolKind,
    pub server_label: String,
    /// Deprecated flat URL; optional when `transport` supplies it.
    pub server_url: Option<String>,
    /// Object map or array of `{name,value}` headers.
    pub headers: Option<Value>,
    pub transport: Option<McpTransportRequest>,
    /// `"always"`, `"never"`, or `{always,never,default}` filter object.
    pub require_approval: Option<Value>,
    /// String array or filter object.
    pub allowed_tools: Option<Value>,
    /// Peri extension: false disables deferred loading for this server.
    pub defer_loading: Option<bool>,
}

/// Only MCP tools are implemented.
#[derive(ToSchema)]
pub enum McpToolKind {
    #[serde(rename = "mcp")]
    Mcp,
}

/// Supported official HTTP MCP transport.
#[derive(ToSchema)]
pub struct McpTransportRequest {
    #[serde(rename = "type")]
    pub kind: McpTransportKind,
    pub server_url: String,
    pub headers: Option<Value>,
    pub authorization: Option<String>,
}

/// Only `http` transport is implemented; `stdio` returns 422.
#[derive(ToSchema)]
pub enum McpTransportKind {
    #[serde(rename = "http")]
    Http,
}

/// Initial session input union.
#[derive(ToSchema)]
#[serde(untagged)]
pub enum CreateSessionInput {
    Text(String),
    Blocks(Vec<ContentBlock>),
    OfficialMessages(Vec<OfficialUserMessage>),
}

/// One official user message in `input`.
#[derive(ToSchema)]
pub struct OfficialUserMessage {
    #[serde(rename = "type")]
    pub kind: Option<OfficialMessageKind>,
    pub role: UserRole,
    pub content: Vec<OfficialInputContent>,
}

/// Optional official message discriminator.
#[derive(ToSchema)]
pub enum OfficialMessageKind {
    #[serde(rename = "message")]
    Message,
}

/// Official role accepted by create input.
#[derive(ToSchema)]
pub enum UserRole {
    #[serde(rename = "user")]
    User,
}

/// One official input text block.
#[derive(ToSchema)]
pub struct OfficialInputContent {
    #[serde(rename = "type")]
    pub kind: OfficialInputTextKind,
    pub text: String,
}

/// Only `input_text` is accepted.
#[derive(ToSchema)]
pub enum OfficialInputTextKind {
    #[serde(rename = "input_text")]
    InputText,
}

/// Environment requested for a session.
#[derive(ToSchema)]
pub struct SessionEnvironmentRequest {
    /// `none` (default) or `openai_hosted`; other values return 422.
    #[serde(rename = "type")]
    pub kind: Option<SessionEnvironmentKind>,
    /// Optional hosted environment id; forbidden with `type: none`.
    pub environment_id: Option<String>,
    /// Vault network policy for hosted sessions:
    /// `{access:"restricted", allowed_domains:[...]}`.
    pub network: Option<Value>,
}

/// Session environment kinds.
#[derive(ToSchema)]
pub enum SessionEnvironmentKind {
    #[serde(rename = "none")]
    None,
    #[serde(rename = "openai_hosted")]
    OpenAiHosted,
}

/// `POST /v1/agents/sessions/{logical_id}` body. Empty body, `null` or `{}`
/// is a read-only no-op.
#[derive(ToSchema)]
pub struct UpdateSessionRequest {
    pub agent: Option<UpdateSessionAgentRequest>,
    pub metadata: Option<BTreeMap<String, String>>,
    #[serde(rename = "prompt_cache_options")]
    pub prompt_cache_options: Option<PromptCacheOptions>,
    pub review: Option<ReviewMode>,
    pub spend_control: Option<SpendControlRequest>,
    pub access_programs: Option<Vec<String>>,
    pub vault_ids: Option<Vec<String>>,
}

/// Agent fields accepted by session update.
#[derive(ToSchema)]
pub struct UpdateSessionAgentRequest {
    pub model: Option<String>,
    pub tools: Option<Vec<McpToolRequest>>,
    /// Accepted for shape validation then rejected with 422.
    pub reasoning: Option<Value>,
    /// Accepted for shape validation then rejected with 422.
    pub service_tier: Option<Value>,
    /// Instructions are frozen at session create; any value returns 422.
    pub instructions: Option<Value>,
    /// Rebind spellings are rejected with 400.
    pub agent_id: Option<Value>,
    pub id: Option<Value>,
    pub name: Option<Value>,
}

/// `POST /v1/agents/sessions/{logical_id}/events` body.
#[derive(ToSchema)]
pub struct SubmitEventRequest {
    /// Official envelope: an array of exactly one event. Cannot be combined
    /// with native fields.
    #[schema(required = false)]
    pub events: Vec<SubmitEventItem>,
    /// Native input idempotency UUID; `Idempotency-Key` may derive it.
    #[serde(rename = "inputId")]
    pub input_id: Option<String>,
    /// Native input kind: `user` (default) or `control`.
    pub kind: Option<NativeEventKind>,
    /// Native input mode: `turn` (default) or `steer`.
    pub mode: Option<NativeEventMode>,
    /// Native message text (max 1 MiB).
    pub text: Option<String>,
    /// Native text content blocks.
    #[schema(required = false)]
    pub attachments: Vec<ContentBlock>,
    /// Native plugin selections, accepted verbatim.
    #[serde(rename = "pluginSelections")]
    #[schema(required = false)]
    pub plugin_selections: Vec<String>,
    /// Native draft text echoed in the input fingerprint.
    #[serde(rename = "originalDraft")]
    pub original_draft: Option<String>,
}

/// Native event kind.
#[derive(ToSchema)]
pub enum NativeEventKind {
    #[serde(rename = "user")]
    User,
    #[serde(rename = "control")]
    Control,
}

/// Native event mode.
#[derive(ToSchema)]
pub enum NativeEventMode {
    #[serde(rename = "turn")]
    Turn,
    #[serde(rename = "steer")]
    Steer,
}

/// One official event envelope item.
#[derive(ToSchema)]
#[serde(untagged)]
pub enum SubmitEventItem {
    InputMessage(OfficialInputMessageEvent),
    Cancel(OfficialCancelEvent),
    ApprovalResult(ApprovalResultEvent),
    ElicitationResult(ElicitationResultEvent),
}

/// Official message input event.
#[derive(ToSchema)]
pub struct OfficialInputMessageEvent {
    #[serde(rename = "type")]
    pub kind: OfficialInputMessageEventType,
    pub input: Vec<OfficialUserMessage>,
}

/// `agent.session.input.message` discriminator.
#[derive(ToSchema)]
pub enum OfficialInputMessageEventType {
    #[serde(rename = "agent.session.input.message")]
    InputMessage,
}

/// Official cancel event.
#[derive(ToSchema)]
pub struct OfficialCancelEvent {
    #[serde(rename = "type")]
    pub kind: OfficialCancelEventType,
    /// Optional turn target matching `^turn_[!-~]{6,128}$`.
    pub turn_id: Option<String>,
}

/// `agent.session.input.cancel` discriminator.
#[derive(ToSchema)]
pub enum OfficialCancelEventType {
    #[serde(rename = "agent.session.input.cancel")]
    Cancel,
}

/// Official MCP approval result event.
#[derive(ToSchema)]
pub struct ApprovalResultEvent {
    #[serde(rename = "type")]
    pub kind: ApprovalResultEventType,
    pub request_id: String,
    pub response: Option<ApprovalResultResponse>,
    /// Native top-level extension; must agree with `response.decision`.
    pub decision: Option<ApprovalDecisionValue>,
}

/// `agent.session.input.mcp_approval_request_result` discriminator.
#[derive(ToSchema)]
pub enum ApprovalResultEventType {
    #[serde(rename = "agent.session.input.mcp_approval_request_result")]
    ApprovalResult,
}

/// Approval decision response.
#[derive(ToSchema)]
pub struct ApprovalResultResponse {
    #[serde(rename = "type")]
    pub kind: ApprovalToolCallType,
    pub decision: ApprovalDecisionValue,
}

/// `mcp_tool_call` response discriminator.
#[derive(ToSchema)]
pub enum ApprovalToolCallType {
    #[serde(rename = "mcp_tool_call")]
    McpToolCall,
}

/// Approval decision values.
#[derive(ToSchema)]
pub enum ApprovalDecisionValue {
    #[serde(rename = "approve")]
    Approve,
    #[serde(rename = "deny")]
    Deny,
    #[serde(rename = "cancel")]
    Cancel,
}

/// AskUserQuestion elicitation result event.
#[derive(ToSchema)]
pub struct ElicitationResultEvent {
    #[serde(rename = "type")]
    pub kind: ElicitationResultEventType,
    pub request_id: String,
    pub response: ElicitationResultResponse,
}

/// `agent.session.input.peri_elicitation_request_result` discriminator.
#[derive(ToSchema)]
pub enum ElicitationResultEventType {
    #[serde(rename = "agent.session.input.peri_elicitation_request_result")]
    ElicitationResult,
}

/// Elicitation response variant.
#[derive(ToSchema)]
pub struct ElicitationResultResponse {
    pub action: ElicitationAction,
    pub content: Option<BTreeMap<String, ElicitationAnswer>>,
}

/// Elicitation actions.
#[derive(ToSchema)]
pub enum ElicitationAction {
    #[serde(rename = "accept")]
    Accept,
    #[serde(rename = "decline")]
    Decline,
    #[serde(rename = "cancel")]
    Cancel,
}

/// Elicitation answer: one string or a list of strings.
#[derive(ToSchema)]
#[serde(untagged)]
pub enum ElicitationAnswer {
    Text(String),
    Choices(Vec<String>),
}

/// `POST /v1/agents/environments` body.
#[derive(ToSchema)]
pub struct CreateEnvironmentRequest {
    pub environment: EnvironmentCreateRequest,
}

/// Official environment create object. Only `openai_hosted` is implemented;
/// recognized optional collections must be empty.
#[derive(ToSchema)]
pub struct EnvironmentCreateRequest {
    #[serde(rename = "type")]
    pub kind: EnvironmentCreateKind,
    /// Recognized no-op fields (`files`, `setup_commands`, `packages`,
    /// `network`, `env`, `skills`, `plugins`, `vault_ids`,
    /// `capability_directories`, `desktop`, `environment_template_id`,
    /// `container_size`) must be `null`, `[]` or `{}`.
    pub files: Option<Value>,
    #[serde(rename = "setup_commands")]
    pub setup_commands: Option<Value>,
    pub packages: Option<Value>,
    pub network: Option<Value>,
    pub env: Option<Value>,
    pub skills: Option<Value>,
    pub plugins: Option<Value>,
    pub vault_ids: Option<Value>,
    pub capability_directories: Option<Value>,
    pub desktop: Option<Value>,
    pub environment_template_id: Option<Value>,
    pub container_size: Option<Value>,
}

/// Environment create kind.
#[derive(ToSchema)]
pub enum EnvironmentCreateKind {
    #[serde(rename = "openai_hosted")]
    OpenAiHosted,
}

/// `POST /v1/agents/environments/{environment_id}/files` body.
#[derive(ToSchema)]
pub struct EnvironmentFileCreateRequest {
    /// Only `inline` is implemented; `file_id` returns 422.
    #[serde(rename = "type")]
    pub kind: EnvironmentFileKind,
    /// Logical workspace path under `/workspace/`.
    #[schema(required = false)]
    pub path: String,
    /// Standard padded base64 bytes; decoded length at most 4 MiB.
    #[schema(required = false)]
    pub data: String,
    /// Official file reference; unsupported (422).
    #[schema(required = false)]
    pub file_id: String,
}

/// Environment file create variants.
#[derive(ToSchema)]
pub enum EnvironmentFileKind {
    #[serde(rename = "inline")]
    Inline,
    #[serde(rename = "file_id")]
    FileId,
}

/// `GET /v1/agents/sessions` page (`CursorPage<AgentSession>`).
#[derive(ToSchema)]
pub struct SessionPage {
    pub object: String,
    pub data: Vec<SessionView>,
    pub has_more: bool,
    #[serde(rename = "hasMore")]
    #[schema(rename = "hasMore")]
    pub has_more_camel: bool,
    #[serde(rename = "nextCursor")]
    #[schema(rename = "nextCursor", required = true)]
    pub next_cursor: Option<String>,
}

/// `GET /v1/agents/sessions/{id}/turns` page.
#[derive(ToSchema)]
pub struct TurnPage {
    pub object: String,
    pub data: Vec<OfficialTurn>,
    pub has_more: bool,
    #[serde(rename = "hasMore")]
    #[schema(rename = "hasMore")]
    pub has_more_camel: bool,
    #[serde(rename = "nextCursor")]
    #[schema(rename = "nextCursor", required = true)]
    pub next_cursor: Option<String>,
}

/// `GET /v1/agents/sessions/{id}/subagents` page.
#[derive(ToSchema)]
pub struct SubagentPage {
    pub object: String,
    pub data: Vec<OfficialSubagent>,
    pub has_more: bool,
    #[serde(rename = "hasMore")]
    #[schema(rename = "hasMore")]
    pub has_more_camel: bool,
    #[serde(rename = "nextCursor")]
    #[schema(rename = "nextCursor", required = true)]
    pub next_cursor: Option<String>,
}

/// `GET /v1/agents/sessions/{id}/items` page.
#[derive(ToSchema)]
pub struct ItemPage {
    #[serde(rename = "logicalId")]
    #[schema(rename = "logicalId")]
    pub logical_id: String,
    pub object: String,
    pub items: Vec<ItemView>,
    pub data: Vec<OfficialSessionItem>,
    #[serde(rename = "nextCursor")]
    #[schema(rename = "nextCursor", required = true)]
    pub next_cursor: Option<u64>,
    #[serde(rename = "lastItemSeq")]
    #[schema(rename = "lastItemSeq")]
    pub last_item_seq: u64,
    pub has_more: bool,
    #[serde(rename = "hasMore")]
    #[schema(rename = "hasMore")]
    pub has_more_camel: bool,
    pub order: ItemOrder,
}

/// `DELETE /v1/agents/environments/{environment_id}` response.
#[derive(ToSchema)]
pub struct EnvironmentDeleted {
    pub id: String,
    pub object: String,
    pub deleted: bool,
}

/// `GET /v1/models` response.
#[derive(ToSchema)]
pub struct OpenAiModelListResponse {
    pub object: String,
    pub data: Vec<OpenAiModel>,
}

/// One configured model alias.
#[derive(ToSchema)]
pub struct OpenAiModel {
    pub id: String,
    pub object: String,
    pub created: u64,
    pub owned_by: String,
}

/// `POST /v1/chat/completions` request; non-`model` fields are forwarded.
#[derive(ToSchema)]
pub struct ChatCompletionsRequest {
    /// Configured profile alias; rewritten to the internal route.
    pub model: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

/// `POST .../events` response: accepted input or approval/elicitation receipt.
#[derive(ToSchema)]
#[serde(untagged)]
pub enum SubmitEventResponse {
    Input(crate::domain::InputOutcome),
    Approval(crate::domain::approval::ApprovalReceipt),
}

/// `POST /v1/chat/completions` success body passthrough.
pub struct ChatCompletionResponse;

impl utoipa::PartialSchema for ChatCompletionResponse {
    fn schema() -> utoipa::openapi::RefOr<utoipa::openapi::Schema> {
        utoipa::openapi::ObjectBuilder::new()
            .schema_type(utoipa::openapi::schema::SchemaType::AnyValue)
            .description(Some(
                "Opaque upstream OpenAI chat-completions JSON response; not reserialized by the gateway.",
            ))
            .into()
    }
}

impl ToSchema for ChatCompletionResponse {}
