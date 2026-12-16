//! Official Automations and their delivery records
//! (`openai@7.60.0` `Automation`, `AutomationInvocation`).
//!
//! An automation is a saved schedule plus a target. Delivery semantics live in
//! the scheduler; this module owns the durable shape:
//!
//! - a periodic automation stores `expression`/`timezone`, a one-time one
//!   stores `run_at`; `next_run_at` is internal and never projected;
//! - `status` is `active`/`paused` for periodic and additionally `completed`
//!   for one-time schedules;
//! - an invocation stores the occurrence it belongs to (`scheduled_at`) plus
//!   the claim/lease facts the multi-replica worker needs, and only the public
//!   projection is returned.
//!
//! `completed` means the delivery was accepted by the session, not that the
//! agent's work finished (official wording, `.peri/plans/
//! swarm-agents-automations-templates.md` §5.3).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::agents::{AgentDefinition, AgentText, Compaction, Experimental, MultiAgent};
use super::agents::{AgentReasoning, PersistedAgentTool, ServiceTier};
use super::environment_template::{
    TemplateDesktop, TemplateNetworkView, TemplatePackages, TemplateSkill,
};
use super::ResourcePage;

/// Official `Automation.object`.
pub const AUTOMATION_OBJECT: &str = "agent.automation";
/// Official `AutomationDeleted.object`.
pub const AUTOMATION_DELETED_OBJECT: &str = "agent.automation.deleted";
/// Official `AutomationInvocation.object`.
pub const AUTOMATION_INVOCATION_OBJECT: &str = "agent.automation.invocation";

/// Official `Automation.type`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationKind {
    Once,
    Periodic,
}

impl AutomationKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Once => "once",
            Self::Periodic => "periodic",
        }
    }
}

/// Official `Automation.status`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationStatus {
    Active,
    Paused,
    Completed,
}

impl AutomationStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Paused => "paused",
            Self::Completed => "completed",
        }
    }
}

/// Official `Automation.pause_reason`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum PauseReason {
    TargetSessionFailed,
}

impl PauseReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::TargetSessionFailed => "target_session_failed",
        }
    }
}

/// Official `Automation.created_by`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationCreatedBy {
    /// `POST /v1/agents/automations` records the developer.
    Developer,
    /// Reserved for an agent-created automation; this deployment never mints
    /// one, but the persisted identity keeps the official shape.
    Agent {
        session_id: String,
        tool_call_id: String,
    },
}

/// Saved environment selection.
///
/// The request layer accepts only `none` and a hosted environment with no
/// overrides and an optional `environment_id`; every official override field
/// is a `422` before a target is built. The official response projection
/// therefore carries the override fields as explicit `null`s
/// ([`AutomationEnvironmentView`]).
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationEnvironment {
    None,
    #[serde(rename = "openai_hosted")]
    OpenAiHosted {
        #[serde(default)]
        environment_id: Option<String>,
    },
}

/// Official `AutomationEnvironmentResourceOpenAIHosted.container_size`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum ContainerSize {
    Small,
    Medium,
    Large,
}

/// Official hosted-environment projection.
///
/// Every override field is `null` in this deployment; `environment_id` may be
/// set by a prewarmed target. `env`/`setup_commands` never exist in the
/// response.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AutomationHostedEnvironmentView {
    #[schema(required = true)]
    pub capability_directories: Option<Vec<String>>,
    #[schema(required = true)]
    pub container_size: Option<ContainerSize>,
    #[schema(required = true)]
    pub desktop: Option<TemplateDesktop>,
    #[schema(required = true)]
    pub environment_id: Option<String>,
    #[schema(required = true)]
    pub environment_template_id: Option<String>,
    #[schema(required = true)]
    pub files: Option<Vec<Value>>,
    #[schema(required = true)]
    pub network: Option<TemplateNetworkView>,
    #[schema(required = true)]
    pub packages: Option<TemplatePackages>,
    #[schema(required = true)]
    pub plugins: Option<Vec<Value>>,
    #[schema(required = true)]
    pub skills: Option<Vec<TemplateSkill>>,
}

/// Official `AutomationEnvironment` projection.
///
/// `None` is a marker variant while `OpenAiHosted` carries the full hosted
/// environment; boxing would push indirection into every match site for a value
/// built once per automation.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationEnvironmentView {
    None,
    #[serde(rename = "openai_hosted")]
    OpenAiHosted(AutomationHostedEnvironmentView),
}

impl From<&AutomationEnvironment> for AutomationEnvironmentView {
    fn from(environment: &AutomationEnvironment) -> Self {
        match environment {
            AutomationEnvironment::None => Self::None,
            AutomationEnvironment::OpenAiHosted { environment_id } => {
                Self::OpenAiHosted(AutomationHostedEnvironmentView {
                    capability_directories: None,
                    container_size: None,
                    desktop: None,
                    environment_id: environment_id.clone(),
                    environment_template_id: None,
                    files: None,
                    network: None,
                    packages: None,
                    plugins: None,
                    skills: None,
                })
            }
        }
    }
}

/// Official input message role.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum InputRole {
    #[default]
    User,
}

/// Official input item type (`type` is optional in the params).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum InputMessageKind {
    #[default]
    Message,
}

/// Accepted message content. Image/file input is rejected by the request
/// layer, so only text exists here and any other tag fails loudly.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationInputContent {
    InputText { text: String },
}

impl AutomationInputContent {
    #[must_use]
    pub fn text(&self) -> &str {
        match self {
            Self::InputText { text } => text,
        }
    }
}

/// One official `AgentSessionInputMessageParam`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AutomationInputMessage {
    pub content: Vec<AutomationInputContent>,
    #[serde(default)]
    pub role: InputRole,
    #[serde(rename = "type", default)]
    pub kind: InputMessageKind,
}

impl AutomationInputMessage {
    /// The text delivered to the new session: one paragraph per message.
    #[must_use]
    pub fn join_texts(texts: &[Self]) -> String {
        texts
            .iter()
            .map(|message| {
                message
                    .content
                    .iter()
                    .map(AutomationInputContent::text)
                    .collect::<Vec<_>>()
                    .join("")
            })
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// Inline agent configuration of a `new_session` target.
///
/// It deliberately has no `name`/`metadata`: the official inline target agent
/// has no such fields, and session metadata belongs to the target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AutomationAgentConfig {
    pub model: String,
    #[serde(default)]
    #[schema(required = true)]
    pub instructions: Option<String>,
    #[serde(default)]
    pub tools: Vec<PersistedAgentTool>,
    #[serde(default)]
    pub multi_agent: MultiAgent,
    #[serde(default)]
    pub reasoning: AgentReasoning,
    #[serde(default)]
    pub service_tier: ServiceTier,
    #[serde(default)]
    pub text: AgentText,
    #[serde(default)]
    pub compaction: Compaction,
    #[serde(default)]
    pub experimental: Experimental,
}

impl From<&AgentDefinition> for AutomationAgentConfig {
    fn from(definition: &AgentDefinition) -> Self {
        Self {
            model: definition.model.clone(),
            instructions: definition.instructions.clone(),
            tools: definition.tools.clone(),
            multi_agent: definition.multi_agent,
            reasoning: definition.reasoning,
            service_tier: definition.service_tier,
            text: definition.text.clone(),
            compaction: definition.compaction,
            experimental: definition.experimental,
        }
    }
}

/// Saved target configuration.
///
/// The persisted JSON keeps `agent_id` and `session_id` keys even when they are
/// `null`: `swarm_automations` has generated CHECKs that compare the typed
/// columns with `target_json->>'agent_id'` / `->>'session_id'`.
/// `NewSession` is much larger than `ExistingSession` (`environment` + agent
/// config + `input`); the target is built once per automation, so the enum
/// carries the size instead of boxing every field.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum AutomationTarget {
    NewSession {
        #[serde(default)]
        agent: Option<AutomationAgentConfig>,
        #[serde(default)]
        agent_id: Option<String>,
        environment: AutomationEnvironment,
        input: Vec<AutomationInputMessage>,
        #[serde(default)]
        metadata: BTreeMap<String, String>,
        #[serde(default)]
        vault_ids: Vec<String>,
        /// Always `null`; present so the JSON/column CHECK holds.
        #[serde(default)]
        session_id: Option<String>,
    },
    ExistingSession {
        instructions: String,
        session_id: String,
        /// Always `null`; present so the JSON/column CHECK holds.
        #[serde(default)]
        agent_id: Option<String>,
    },
}

impl AutomationTarget {
    /// Referenced saved-agent identity, if the target uses one.
    #[must_use]
    pub fn agent_id(&self) -> Option<&str> {
        match self {
            Self::NewSession { agent_id, .. } => agent_id.as_deref(),
            Self::ExistingSession { .. } => None,
        }
    }

    /// Target session identity, if the target delivers to an existing session.
    #[must_use]
    pub fn session_id(&self) -> Option<&str> {
        match self {
            Self::ExistingSession { session_id, .. } => Some(session_id),
            Self::NewSession { .. } => None,
        }
    }

    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NewSession { .. } => "new_session",
            Self::ExistingSession { .. } => "existing_session",
        }
    }
}

/// Official resolved target projection.
/// Same shape as [`AutomationTarget`]: the resolved `NewSession` variant stays
/// unboxed.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum OfficialAutomationTarget {
    NewSession {
        #[schema(required = true)]
        agent: Option<AutomationAgentConfig>,
        #[schema(required = true)]
        agent_id: Option<String>,
        environment: AutomationEnvironmentView,
        input: Vec<AutomationInputMessage>,
        metadata: BTreeMap<String, String>,
        vault_ids: Vec<String>,
    },
    ExistingSession {
        instructions: String,
        session_id: String,
    },
}

impl From<&AutomationTarget> for OfficialAutomationTarget {
    fn from(target: &AutomationTarget) -> Self {
        match target {
            AutomationTarget::NewSession {
                agent,
                agent_id,
                environment,
                input,
                metadata,
                vault_ids,
                ..
            } => Self::NewSession {
                agent: agent.clone(),
                agent_id: agent_id.clone(),
                environment: AutomationEnvironmentView::from(environment),
                input: input.clone(),
                metadata: metadata.clone(),
                vault_ids: vault_ids.clone(),
            },
            AutomationTarget::ExistingSession {
                instructions,
                session_id,
                ..
            } => Self::ExistingSession {
                instructions: instructions.clone(),
                session_id: session_id.clone(),
            },
        }
    }
}

/// One schedule; the variant is the automation type.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum AutomationSchedule {
    Periodic {
        expression: String,
        timezone: String,
    },
    Once {
        run_at: i64,
    },
}

impl AutomationSchedule {
    #[must_use]
    pub fn kind(&self) -> AutomationKind {
        match self {
            Self::Periodic { .. } => AutomationKind::Periodic,
            Self::Once { .. } => AutomationKind::Once,
        }
    }

    #[must_use]
    pub fn expression(&self) -> Option<&str> {
        match self {
            Self::Periodic { expression, .. } => Some(expression),
            Self::Once { .. } => None,
        }
    }

    #[must_use]
    pub fn timezone(&self) -> Option<&str> {
        match self {
            Self::Periodic { timezone, .. } => Some(timezone),
            Self::Once { .. } => None,
        }
    }

    #[must_use]
    pub fn run_at(&self) -> Option<i64> {
        match self {
            Self::Once { run_at } => Some(*run_at),
            Self::Periodic { .. } => None,
        }
    }
}

/// One persisted automation row.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationRow {
    pub id: String,
    /// Unix seconds.
    pub created_at: i64,
    pub name: String,
    pub status: AutomationStatus,
    pub pause_reason: Option<PauseReason>,
    pub created_by: AutomationCreatedBy,
    pub metadata: BTreeMap<String, String>,
    pub schedule: AutomationSchedule,
    /// Internal next occurrence (Unix seconds); never projected.
    pub next_run_at: Option<i64>,
    pub target: AutomationTarget,
}

impl AutomationRow {
    #[must_use]
    pub fn kind(&self) -> AutomationKind {
        self.schedule.kind()
    }

    #[must_use]
    pub fn object(&self) -> OfficialAutomation {
        let target = OfficialAutomationTarget::from(&self.target);
        match &self.schedule {
            AutomationSchedule::Periodic {
                expression,
                timezone,
            } => OfficialAutomation::Periodic(PeriodicAutomation {
                id: self.id.clone(),
                object: AUTOMATION_OBJECT.to_owned(),
                created_at: self.created_at,
                created_by: self.created_by.clone(),
                metadata: self.metadata.clone(),
                name: self.name.clone(),
                status: self.status,
                target,
                timezone: timezone.clone(),
                expression: expression.clone(),
                pause_reason: self.pause_reason,
            }),
            AutomationSchedule::Once { run_at } => OfficialAutomation::Once(OneTimeAutomation {
                id: self.id.clone(),
                object: AUTOMATION_OBJECT.to_owned(),
                created_at: self.created_at,
                created_by: self.created_by.clone(),
                metadata: self.metadata.clone(),
                name: self.name.clone(),
                status: self.status,
                target,
                run_at: *run_at,
                pause_reason: self.pause_reason,
            }),
        }
    }
}

/// Row state an update was computed from.
///
/// A patch that changes the schedule or target only applies while these three
/// fields still match the stored row; otherwise a concurrent tick or resume
/// would be overwritten by values derived from a stale read.
#[derive(Clone, Debug, PartialEq)]
pub struct AutomationExpectation {
    pub schedule: AutomationSchedule,
    pub next_run_at: Option<i64>,
    pub target: AutomationTarget,
}

/// One `automations.update` write. Every field is optional; the official
/// service decides which fields each status accepts.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AutomationPatch {
    pub name: Option<String>,
    pub metadata: Option<BTreeMap<String, String>>,
    pub target: Option<AutomationTarget>,
    /// Replacement schedule of the same type; `None` keeps it.
    pub schedule: Option<AutomationSchedule>,
    /// Replacement `next_run_at`; `None` keeps the stored value.
    pub next_run_at: Option<i64>,
    /// Precondition of a schedule/target write; never applied to the row.
    pub expected: Option<AutomationExpectation>,
}

impl AutomationPatch {
    /// Apply the patch to a stored row. Shared by both store implementations
    /// so their update semantics cannot drift.
    pub fn apply_to(&self, row: &mut AutomationRow) {
        if let Some(name) = &self.name {
            row.name.clone_from(name);
        }
        if let Some(metadata) = &self.metadata {
            row.metadata.clone_from(metadata);
        }
        if let Some(target) = &self.target {
            row.target.clone_from(target);
        }
        if let Some(schedule) = &self.schedule {
            row.schedule = schedule.clone();
        }
        if let Some(next_run_at) = self.next_run_at {
            row.next_run_at = Some(next_run_at);
        }
    }
}

/// Official periodic `Automation`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct PeriodicAutomation {
    pub id: String,
    pub object: String,
    pub created_at: i64,
    pub created_by: AutomationCreatedBy,
    pub expression: String,
    pub metadata: BTreeMap<String, String>,
    pub name: String,
    /// `active` or `paused`; `completed` is one-time only.
    pub status: AutomationStatus,
    pub target: OfficialAutomationTarget,
    pub timezone: String,
    /// Always emitted; usually `null`.
    #[schema(required = true)]
    pub pause_reason: Option<PauseReason>,
}

/// Official one-time `Automation`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OneTimeAutomation {
    pub id: String,
    pub object: String,
    pub created_at: i64,
    pub created_by: AutomationCreatedBy,
    pub metadata: BTreeMap<String, String>,
    pub name: String,
    pub run_at: i64,
    pub status: AutomationStatus,
    pub target: OfficialAutomationTarget,
    /// Always emitted; usually `null`.
    #[schema(required = true)]
    pub pause_reason: Option<PauseReason>,
}

/// Official `Automation` union.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum OfficialAutomation {
    Periodic(PeriodicAutomation),
    Once(OneTimeAutomation),
}

/// Official `AutomationDeleted`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct AutomationDeleted {
    pub id: String,
    pub deleted: bool,
    pub object: String,
}

impl AutomationDeleted {
    #[must_use]
    pub fn new(id: &str) -> Self {
        Self {
            id: id.to_owned(),
            deleted: true,
            object: AUTOMATION_DELETED_OBJECT.to_owned(),
        }
    }
}

/// Official `AutomationInvocation.status`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum InvocationStatus {
    Queued,
    Completed,
    Failed,
    Skipped,
}

impl InvocationStatus {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Skipped => "skipped",
        }
    }
}

/// Official `AutomationInvocation.skip_reason`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum SkipReason {
    PendingDelivery,
}

impl SkipReason {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::PendingDelivery => "pending_delivery",
        }
    }
}

/// Official `AutomationInvocation.error`.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct InvocationError {
    pub code: String,
    pub message: String,
}

impl InvocationError {
    #[must_use]
    pub fn new(code: &str, message: &str) -> Self {
        Self {
            code: code.to_owned(),
            message: message.to_owned(),
        }
    }
}

/// Official `AutomationInvocation.source`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
#[derive(utoipa::ToSchema)]
pub enum InvocationSource {
    Manual,
    Automation { automation: Box<OfficialAutomation> },
}

impl InvocationSource {
    /// Snapshot the automation as it was when the occurrence was enqueued.
    #[must_use]
    pub fn scheduled(automation: &AutomationRow) -> Self {
        Self::Automation {
            automation: Box::new(automation.object()),
        }
    }
}

/// One persisted delivery record.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InvocationRow {
    pub automation_id: String,
    pub id: String,
    /// Unix seconds.
    pub created_at: i64,
    /// Intended occurrence; `None` for a manual run.
    pub scheduled_at: Option<i64>,
    pub status: InvocationStatus,
    pub source: InvocationSource,
    /// Target or newly created session, when known.
    pub session_id: Option<String>,
    pub error: Option<InvocationError>,
    pub skip_reason: Option<SkipReason>,
    /// Internal claim facts; never projected.
    pub claimed_by: Option<String>,
    pub lease_expires_at: Option<i64>,
    pub attempts: u32,
    pub finished_at: Option<i64>,
}

impl InvocationRow {
    #[must_use]
    pub fn object(&self) -> OfficialAutomationInvocation {
        OfficialAutomationInvocation {
            id: self.id.clone(),
            automation_id: self.automation_id.clone(),
            object: AUTOMATION_INVOCATION_OBJECT.to_owned(),
            created_at: self.created_at,
            scheduled_at: self.scheduled_at,
            session_id: self.session_id.clone(),
            status: self.status,
            error: self.error.clone(),
            skip_reason: self.skip_reason,
            source: self.source.clone(),
        }
    }
}

/// Official `AutomationInvocation`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, utoipa::ToSchema)]
pub struct OfficialAutomationInvocation {
    pub id: String,
    pub automation_id: String,
    pub object: String,
    pub created_at: i64,
    #[schema(required = true)]
    pub scheduled_at: Option<i64>,
    #[schema(required = true)]
    pub session_id: Option<String>,
    pub status: InvocationStatus,
    #[schema(required = true)]
    pub error: Option<InvocationError>,
    #[schema(required = true)]
    pub skip_reason: Option<SkipReason>,
    pub source: InvocationSource,
}

/// One occurrence claim: advance the schedule and insert its invocation in one
/// transaction. `UPDATE` of the schedule must be conditional on
/// `next_run_at = expected_next_run_at` so exactly one replica wins.
#[derive(Clone, Debug, PartialEq)]
pub struct ClaimAutomation {
    pub id: String,
    pub expected_next_run_at: i64,
    /// New status: `active` for periodic, `completed` for a one-time occurrence.
    pub next_status: AutomationStatus,
    /// New `next_run_at`; `None` means the schedule is finished or paused.
    pub next_run_at: Option<i64>,
    /// The invocation to enqueue; `scheduled_at` must equal the occurrence.
    pub invocation: InvocationRow,
}

/// Pause to apply in the same write as an invocation's terminal state.
///
/// `expected_target` keeps a delivery that failed against an old target from
/// pausing an automation whose target was replaced in the meantime.
#[derive(Clone, Debug, PartialEq)]
pub struct InvocationPause {
    pub reason: PauseReason,
    pub expected_target: AutomationTarget,
}

/// Terminal write of one claimed invocation.
#[derive(Clone, Debug, PartialEq)]
pub struct InvocationDone {
    pub automation_id: String,
    pub id: String,
    pub worker: String,
    pub status: InvocationStatus,
    pub session_id: Option<String>,
    pub error: Option<InvocationError>,
    pub skip_reason: Option<SkipReason>,
    /// Applied atomically with the terminal state when present.
    pub pause: Option<InvocationPause>,
    /// Unix seconds.
    pub finished_at: i64,
}

/// One `CursorPage<Automation>`.
pub type AutomationsPage = ResourcePage<OfficialAutomation>;
/// One `CursorPage<AutomationInvocation>`.
pub type AutomationInvocationsPage = ResourcePage<OfficialAutomationInvocation>;

/// Query window for `GET /v1/agents/automations`.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AutomationWindow {
    pub order: super::ItemOrder,
    pub after: Option<String>,
    pub limit: u32,
    /// Official `session_id` filter over `existing_session` targets.
    pub session_id: Option<String>,
}

impl AutomationWindow {
    #[must_use]
    pub fn desc(limit: u32) -> Self {
        Self {
            order: super::ItemOrder::Desc,
            after: None,
            limit,
            session_id: None,
        }
    }

    #[must_use]
    pub fn fetch_limit(&self) -> u32 {
        self.limit.saturating_add(1)
    }
}

#[cfg(test)]
#[path = "automation_test.rs"]
mod tests;
