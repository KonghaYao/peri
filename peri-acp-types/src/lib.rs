//! Type contract layer between layers. Data contracts plus layer-boundary
//! event/session/runtime contracts (tokio-backed channel types).
//!
//! Active modules:
//! - `event_data` — unstable-event payload structs consumed by peri-tui
//! - `peri_caps` — capability negotiation flags consumed by both peri-acp and peri-tui
//! - `summary` — migrated event DTOs re-exported via peri-acp::event
//! - `messages` — 消息契约（BaseMessage/MessageContent/...），peri-agent 保留 re-export
//! - `thread` — Thread 元数据契约（ThreadMeta/ThreadId/CancelPolicy/AgentStatus...）
//! - `store` — ThreadStore 持久化契约（trait + CompactionChange + MessageFlags）；
//!   纯历史变换见 `store::history`
//! - `session_resources` — 会话资源门面契约（SessionResources + 中性领域 I/O、错误与能力枚举）
//! - `history_page` — 历史分页契约（HistoryCursor/HistoryPage/HistoryPageBounds + 页装配与边界事实的唯一规则）
//! - `history_v2` — Peri History V2 wire 契约（协商 / initial / open/page/seek/body/close / WindowPage / 错误）
//! - `projection` — compact 投影指令纯数据契约
//! - `identity` — §9 身份标识契约（AgentId/EventEnvelope/CancelRequest/...）
//! - `event` / `event_v2` — 事件契约（ExecutorEvent + v2 三层事件 + EventBus + v1 兼容映射）
//! - `session` — session 契约（TurnId/MQ/inbox/cron/AgentRuntime）
//! - `interaction` — HITL/问答交互契约（UserInteractionBroker/...）
//! - `goal` — goal steering 契约（ThreadGoal/GoalStatus/GoalStore/...）
//! - `frozen` — 会话冻结数据契约（FrozenData/ThreadPersistence/...）
//! - `tasks` — 后台任务契约（BgTaskKind/BgRegistryEvent）
//! - `tools` — 工具契约（ToolDefinition / ToolOutput / 执行身份与来源 / dispatcher 端口）
//! - `mcp_apps` — MCP Apps relay 契约（旧 4 方法信封 + 版本常量 + `McpAppsRelayPort`）
//! - `mcp_apps_facade` — 阶段 4a `peri/mcp/apps/*` facade 契约（身份 / 判决 /
//!   快照 / 能力声明 / 预算常量）
//! - `tool_invocation` — canonical 执行身份与来源契约（InvocationId/ToolCallId/InvocationOrigin）
//! - `tool_outcome` — raw 工具结果与远端错误契约（RawToolResult/RemoteToolError 权威定义）
//! - `tool_proxy` — 宿主工具代理名称与字段契约（ToolSearch/ToolInvoke + 迁移期 alias）
//! - `compact` — compact 契约（CompactOutcome/FullEscalationReason + 提取函数）
//! - `error` — 层边界错误契约（AgentError）
//! - `permission` — 权限模式契约（PermissionMode/SharedPermissionMode）
//! - `coordinator` — 会话级 Coordinator 模式开关（Active/BetaEnabled，内存态）
//! - `kanban` — 工作区 Kanban 只读快照载荷（task → item）
//! - `agents` — agent 定义契约（AgentOverrides/AgentCapability）
//! - `command` — slash 命令契约（PromptStopReason/CommandHandler/CommandContext）
//! - `skills` — skill 契约（SkillSource/SkillRoot/SkillMetadata）
//! - `meta_harness` — MetaHarness 契约（MetaHarnessState + SECTION_IDS/MIDDLEWARE_NAMES）
//! - `beta_flags` — Beta flag 注册表与投影/冻结值契约（BETA_FLAGS + BetaFlags）
//! - `cron` — cron 契约（CronTrigger + CronSchedulerPort）
//! - `monitor` — monitor alert 契约（`tasks/get` meta 投影 / delivery id / reminder）
//! - `workflow` — workflow 协议契约（AgentRunParams/ProgressEvent/AgentExecutor/...）
//! - `hooks` — hook 契约（HookEvent/HookType/RegisteredHook/...）
//! - `plugin` — 插件契约（PluginManifest/LoadedPlugin/PluginLoadResult/PluginManagerPort）
//! - `builtin_mcp` — builtin MCP 注册表纯数据（实例 / 原始工具名 / effective name / direct / 声明模板；`v5` 子模块为单出口能力声明与迁移映射，默认路径未切换）
//! - `ports` — 装配注入端口（McpPoolPort/ToolSearchPort/AgentCatalogPort）
//! - `mcp_tool_policy` — 会话 `allowed_tools` 白名单的严格解析与准入判定（唯一权威）

pub mod acp_mcp;
pub mod agents;
pub mod beta_flags;
pub mod builtin_mcp;
pub mod command;
// 注册表顶层 re-export（Phase 2 消费方路径 `peri_acp_types::command_registry::*`，
// 挂载本体在 command.rs 契约子模块区，避免双份模块实例）。
pub use command::command_registry;
pub mod compact;
pub mod compact_reminder;
pub mod configuration;
pub mod coordinator;
pub mod cron;
pub mod error;
pub mod event;
pub mod event_data;
mod event_origin;
pub mod event_v2;
pub mod frozen;
pub mod goal;
pub mod history_common;
pub mod history_page;
pub mod history_page_visibility;
pub mod history_v2;
pub mod history_window;
#[path = "history_window/request.rs"]
mod history_window_request;
pub mod hooks;
pub mod identity;
pub mod interaction;
pub mod kanban;
pub mod mcp;
pub mod mcp_apps;
pub mod mcp_apps_facade;
pub mod mcp_control;
pub mod mcp_skill_registry;
pub mod mcp_tool_policy;
pub use mcp_skill_registry as mcp_skills;
pub mod messages;
pub mod meta_harness;
pub mod model;
pub mod monitor;
pub mod oauth_credentials;
pub mod peri_caps;
pub use peri_caps::PeriCaps;
#[path = "context_archive/archive_chunk_batch.rs"]
mod archive_chunk_batch;
pub mod context_archive;
pub mod permission;
pub mod plugin;
pub mod plugin_scope;
pub mod ports;
pub mod projection;
pub mod recovery;
pub mod runtime;
pub mod sentinel;
pub mod session;
pub mod session_authorization;
pub mod session_export;
pub mod session_resources;
pub mod session_store_deployment;
pub use session_store_deployment as session_store;
#[path = "store/history_projection.rs"]
mod history_projection;
pub mod skills;
pub mod store;
pub mod summary;
pub mod system_reminder;
pub mod tasks;
pub mod thread;
pub mod tool_invocation;
pub mod tool_outcome;
pub mod tool_proxy;
pub mod tools;
pub mod workflow;

pub mod workspace;
pub mod workspace_output;
pub mod workspace_resources;
