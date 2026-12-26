//! Protocol-level types shared by the HTTP layer, the typed ports, and tests.

pub mod agents;
pub mod approval;
pub mod artifact;
pub mod automation;
pub mod catalog;
pub mod cursor;
pub mod elicitation;
pub mod environment;
pub mod environment_template;
pub mod error;
pub mod event;
pub mod history;
pub mod identity;
pub mod input;
pub(crate) mod input_id;
pub mod item;
pub mod mcp;
pub mod official;
pub mod official_item;
pub mod page;
pub mod patch;
pub mod resource_id;
pub mod session;
pub mod session_agent;
pub mod session_resource;
pub mod subagent;
pub mod usage;
pub mod workspace;

pub use agents::{
    AgentDefinition, AgentDeleted, AgentPatch, AgentReasoning, AgentRow, AgentText, AgentsPage,
    Compaction, Experimental, ExperimentalPatch, FunctionAgentTool, McpAgentTool,
    McpConnectionOrigin, McpTransport, MultiAgent, OfficialAgent, PersistedAgentTool,
    ReasoningEffort, ReasoningSummary, ServiceTier, TextFormat, TextVerbosity, WebSearchAgentTool,
    WebSearchContextSize, WebSearchLocation, WebSearchMode, AGENT_DELETED_OBJECT, AGENT_OBJECT,
    DEFAULT_MAX_CONCURRENT_SUBAGENTS, MAX_AGENT_TOOLS_JSON_BYTES,
};
pub use approval::{
    declared as declared_approvals, escalation_servers, required_action_json, requires_answer,
    ApprovalDecision, ApprovalPolicy, RequiredAction, ServerApproval, SettlementReason,
    APPROVAL_ID_PREFIX, MCP_APPROVAL_REQUEST, MCP_TOOL_CALL,
};
pub use artifact::{
    ArtifactRow, ArtifactsWindow, OfficialArtifact, OfficialArtifactDeleted, OfficialArtifactList,
    ARTIFACT_DELETED_OBJECT, ARTIFACT_ID_PREFIX, ARTIFACT_OBJECT, DEFAULT_ARTIFACT_SOURCE,
    MAX_ARTIFACT_IDEMPOTENCY_KEY_CHARS, MAX_ARTIFACT_METADATA_BYTES, MAX_ARTIFACT_NAME_BYTES,
    MAX_ARTIFACT_SOURCE_CHARS,
};
pub use automation::{
    AutomationAgentConfig, AutomationCreatedBy, AutomationDeleted, AutomationEnvironment,
    AutomationEnvironmentView, AutomationExpectation, AutomationHostedEnvironmentView,
    AutomationInputContent, AutomationInputMessage, AutomationInvocationsPage, AutomationKind,
    AutomationPatch, AutomationRow, AutomationSchedule, AutomationStatus, AutomationTarget,
    AutomationWindow, AutomationsPage, ClaimAutomation, ContainerSize, InputMessageKind, InputRole,
    InvocationDone, InvocationError, InvocationPause, InvocationRow, InvocationSource,
    InvocationStatus, OfficialAutomation, OfficialAutomationInvocation, OfficialAutomationTarget,
    OneTimeAutomation, PauseReason, PeriodicAutomation, SkipReason, AUTOMATION_DELETED_OBJECT,
    AUTOMATION_INVOCATION_OBJECT, AUTOMATION_OBJECT,
};
pub use cursor::{Cursor, EventCursor};
pub use environment::{
    EnvironmentError, EnvironmentFilePage, EnvironmentFileRequest, EnvironmentFilesWindow,
    EnvironmentPage, EnvironmentStatus, EnvironmentsWindow, OfficialEnvironment,
    OfficialEnvironmentFile, ENVIRONMENT_FILE_OBJECT, ENVIRONMENT_OBJECT,
    MAX_ENVIRONMENT_FILE_BYTES, OFFICIAL_WORKSPACE_ROOT, OPENAI_HOSTED_ENVIRONMENT,
};
pub use environment_template::{
    EnvironmentTemplateDeleted, EnvironmentTemplatesPage, NetworkAccess,
    OfficialEnvironmentTemplate, TemplateDefinition, TemplateDesktop, TemplateNetwork,
    TemplateNetworkView, TemplatePackages, TemplatePatch, TemplateRow, TemplateSkill,
    ENVIRONMENT_TEMPLATE_DELETED_OBJECT, ENVIRONMENT_TEMPLATE_OBJECT,
};
pub use error::{ErrorCode, ErrorKind, SwarmError};
pub use event::{GapReason, RawFrame, StreamEvent, TurnEvent, TurnFailure};
pub use history::{HistoryPage, HistoryQuery, SubagentQuery};
pub use identity::{new_root_session_id, ActorKey, LogicalId};
pub use input::{
    ContentBlock, Disposition, InputKind, InputMode, InputOutcome, InputState, InputSubmission,
};
pub use item::{ItemDelta, ItemKind, ItemOrder, ItemPage, ItemSource, ItemView, ItemsWindow};
pub use mcp::{McpHeader, McpToolKind, McpToolSpec};
pub use official::{
    turn_id_for_input, turn_id_for_item, user_item_id_for_input, OfficialContent, OfficialEvent,
    OfficialMessageItem, OfficialSession, OfficialSessionError, OfficialTurn, TurnPage, TurnStatus,
    TurnsWindow,
};
pub use page::{
    ResourcePage, ResourceWindow, DEFAULT_RESOURCE_LIMIT, MAX_AGENT_LIMIT, MAX_RESOURCE_LIMIT,
};
pub use patch::UpdateField;
pub use resource_id::{
    issue_id, AGENT_ID_PREFIX, AUTOMATION_ID_PREFIX, AUTOMATION_INVOCATION_ID_PREFIX,
    ENVIRONMENT_TEMPLATE_ID_PREFIX,
};
pub use session::{
    CreateSessionResponse, EnvironmentKind, EnvironmentRef, PromptCacheOptions, PromptCacheTtl,
    SandboxState, SandboxView, SessionDeleted, SessionPage, SessionState, SessionStatus,
    SessionView, SessionsWindow, TurnView, MAX_METADATA_KEY_CHARS, MAX_METADATA_PAIRS,
    MAX_METADATA_VALUE_CHARS,
};
pub use session_agent::{
    public_server_url, AgentSelectionSource, SavedAgentSelection, SessionAgentAttributes,
    SessionAgentOverrides, SessionAgentResource, SessionAgentToolKind, SessionAgentToolResource,
    SessionAgentToolTransport, SESSION_AGENT_ROOT_ID,
};
pub use subagent::{
    OfficialSubagent, SubagentPage, SubagentRecord, SubagentsWindow, SUBAGENT_OBJECT,
};
pub use usage::{
    metrics_session, totals_json, AgentMetrics, AgentMetricsSession, MetricsWindow, TokenSample,
    TurnUsage, UsageCoverage, UsageSample, UsageTotals, MAX_TURN_REQUEST_IDS,
};
pub use workspace::resolve_cwd;
