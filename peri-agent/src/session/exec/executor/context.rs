use std::fmt::{self, Debug, Formatter};
use std::sync::Arc;

use peri_acp_types::interaction::UserInteractionBroker;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::session::SessionAccessPort;
use tokio_util::sync::CancellationToken as AgentCancellationToken;

use crate::agent::langfuse_bridge::LangfuseBridgeLike;
use crate::session::exec::stage_builder::CachedLlmInstances;
use crate::tools::ToolInvocationResolver;

use crate::session::exec::executor::ContinuationRequest;
use crate::session::exec::executor_helpers::CommandLookupFn;
use crate::session::exec::executor_helpers::ForwarderLauncherFn;
use crate::session::exec::executor_helpers::StageBuildFn;

type FrozenRefreshFuture =
    std::pin::Pin<Box<dyn std::future::Future<Output = Result<FrozenSessionData, String>> + Send>>;
type FrozenRefreshFn = dyn Fn() -> FrozenRefreshFuture + Send + Sync;

/// 只在当前 turn 携带，不能进入持久快照或被派生会话继承。
#[derive(Clone)]
pub struct FrozenRefresh(pub Arc<FrozenRefreshFn>);

impl Debug for FrozenRefresh {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("FrozenRefresh")
    }
}

impl FrozenRefresh {
    pub async fn run(&self) -> Option<FrozenSessionData> {
        match peri_time::timeout(std::time::Duration::from_secs(10), (self.0)()).await {
            Ok(Ok(snapshot)) => Some(snapshot),
            Ok(Err(reason)) => {
                tracing::warn!(%reason, "Full Compact 未更新热态快照");
                None
            }
            Err(_) => {
                tracing::warn!("Full Compact 刷新超时");
                None
            }
        }
    }
}

/// Full Compact 刷新成功后写入的热态快照句柄。
///
/// 链、当前 turn 的 Session、宿主渲染闭包与 workflow 执行器共享同一句柄，
/// 读取方只在首次刷新后切换到新快照；旧子线程持有自己的句柄不受影响。
#[derive(Clone, Default)]
pub struct LiveFrozenSnapshot(Arc<parking_lot::RwLock<Option<FrozenSessionData>>>);

impl Debug for LiveFrozenSnapshot {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("LiveFrozenSnapshot")
    }
}

impl LiveFrozenSnapshot {
    /// 读取最近一次已发布的快照；尚未刷新时为 `None`。
    #[must_use]
    pub fn get(&self) -> Option<FrozenSessionData> {
        self.0.read().clone()
    }

    /// 原子发布一份已校验的新快照。
    pub fn set(&self, snapshot: FrozenSessionData) {
        *self.0.write() = Some(snapshot);
    }
}

/// 两次 Full Compact 之间使用同一份会话快照。
///
/// # v2 迁移
///
/// FrozenSessionData 现在委托给 `crate::session::FrozenContext`
/// 作为不可变数据存储，同时保留 v1 兼容的 accessor 方法。
/// 构造时同时产出 `crate::session::FrozenContext` 供 Session::new() 使用。
#[derive(Clone, Debug)]
pub struct FrozenSessionData {
    /// v2 冻结上下文（委托给本 crate session 层）
    v2_frozen: crate::session::FrozenContext,
    /// 当前 turn 的宿主刷新端口，不随冻结内容持久化。
    pub refresh: Option<FrozenRefresh>,
    /// `FrozenContext` 未包含的 CLAUDE.local.md 正文。
    claude_local_md: Option<Arc<str>>,
    /// 共享热态句柄；只在宿主刷新成功后由链写入，不进入持久快照。
    live_snapshot: LiveFrozenSnapshot,
}

impl FrozenSessionData {
    /// L5：从 ACP 宿主渲染产物构造（渲染面 `FrozenSessionData::build` 的
    /// prompt 模板 / CLAUDE.md 解析 / skills 摘要扫描留在 ACP——§0 渲染是
    /// ACP 协议面职责；本构造器是类型迁入后的装配入口，供
    /// `SessionManager::build_frozen_data` 与 print mode 调用）。
    #[must_use]
    pub fn from_frozen_parts(
        v2_frozen: crate::session::FrozenContext,
        claude_local_md: Option<Arc<str>>,
    ) -> Self {
        Self {
            refresh: None,
            v2_frozen,
            claude_local_md,
            live_snapshot: LiveFrozenSnapshot::default(),
        }
    }

    /// 共享热态句柄；同一 turn 的链、Session 与派生入口读取同一份刷新结果。
    #[must_use]
    pub fn live_snapshot(&self) -> LiveFrozenSnapshot {
        self.live_snapshot.clone()
    }

    /// 绑定宿主为本 turn 提供的热态句柄（初始为空，刷新成功后写入）。
    #[must_use]
    pub fn with_live_snapshot(mut self, live_snapshot: LiveFrozenSnapshot) -> Self {
        self.live_snapshot = live_snapshot;
        self
    }

    /// v2 冻结上下文引用（供 Session::new() 使用）
    #[must_use]
    pub fn v2_frozen(&self) -> &crate::session::FrozenContext {
        &self.v2_frozen
    }

    /// 会话内冻结的完整 system prompt 字符串。
    #[must_use]
    pub fn system_prompt(&self) -> &str {
        &self.v2_frozen.system_prompt
    }

    /// 冻结的 CLAUDE.md 内容（已解析 `@import`），无文件时为 None。
    pub fn claude_md(&self) -> Option<&str> {
        // v2 FrozenContext 始终有值，空字符串表示无文件
        let s = &*self.v2_frozen.claude_md;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    /// 冻结的 CLAUDE.local.md 内容，无文件时为 None。
    pub fn claude_local_md(&self) -> Option<&str> {
        self.claude_local_md.as_deref()
    }

    /// 冻结的 skills summary 字符串，无 skills 时为 None。
    pub fn skill_summary(&self) -> Option<&str> {
        let s = &*self.v2_frozen.skill_summary;
        if s.is_empty() {
            None
        } else {
            Some(s)
        }
    }

    /// 会话创建日期（YYYY-MM-DD 格式）。
    #[must_use]
    pub fn date(&self) -> &str {
        &self.v2_frozen.date
    }

    /// 会话创建时的语言偏好（如 "zh-CN"、"en"）。None 表示 auto-detect。
    pub fn language(&self) -> Option<&str> {
        self.v2_frozen.language.as_deref()
    }

    /// 会话级 MetaHarness 冻结状态（段落覆盖 + middleware 关闭集合）。
    ///
    /// 单一事实源为 `v2_frozen.meta_harness`——本 accessor 委托存储，不维护
    /// 第二份副本（设计 §2.3；防止双事实源漂移）。
    #[must_use]
    pub fn meta_harness(&self) -> &peri_acp_types::meta_harness::MetaHarnessState {
        &self.v2_frozen.meta_harness
    }

    /// 冻结运行环境快照（H3）；`None` = 旧快照缺少结构化环境值（unavailable）。
    ///
    /// 单一事实源为 `v2_frozen.runtime_env`——渲染面只消费该快照，不在调用时
    /// 重新探测（ARC-FROZEN-001）。
    pub fn runtime_env(&self) -> Option<&peri_acp_types::frozen::FrozenRuntimeEnv> {
        self.v2_frozen.runtime_env.as_ref()
    }
}

/// Langfuse 遥测注入面（L5：ACP 宿主从 `LangfuseSession` 构造；None = 禁用）。
///
/// 依赖反转（§0）：执行体不再引用 Controller 层 `LangfuseTracer`，
/// 改为消费三个注入闭包——turn 开始/结束的 trace 钩子与观测旁路 bridge
/// 工厂。bridge 工厂签名 `(provider_display, main_agent_id) -> bridge`，
/// ACP 宿主内部构造 `LangfuseBridge::new(Arc<Mutex<LangfuseTracer>>, …)`
/// （Controller 侧装配，观测旁路）。
/// Langfuse 观测旁路 bridge 工厂（SubAgent 转发器 / EventBus forwarder 用）。
pub type LangfuseBridgeFactory =
    Arc<dyn Fn(String, Option<String>) -> Option<Arc<dyn LangfuseBridgeLike>> + Send + Sync>;
/// auto-classifier LLM 构造闭包（stage 装配注入面）。
pub type AutoClassifierFactory =
    Arc<dyn Fn() -> Arc<tokio::sync::Mutex<Box<dyn peri_model::Model>>> + Send + Sync>;
/// 子 agent 模型工厂（支持 SubAgent LLM 缓存复用；stage 装配注入面）。
///
/// H1：只产出模型来源（[`SubagentLlmSource`](crate::session::subagent::SubagentLlmSource)），不封装 `AgentModelBridge`——
/// bridge 由有子链可用的一方（Agent 层 session factory）在子链装配点统一装
/// with_system 身份与请求时 contribution provider。
pub type SubagentLlmFactory =
    Arc<dyn Fn(Option<&str>) -> crate::session::subagent::SubagentLlmSource + Send + Sync>;
/// 防御性 frozen 构建器（ACP 宿主渲染面构造；turn.frozen=None 时回落）。
pub type FrozenFallbackBuilder = Arc<dyn Fn(&str, Option<&str>) -> FrozenSessionData + Send + Sync>;
/// turn 结束 Langfuse 钩子（返回 flush JoinHandle，drop = fire-and-forget）。
pub type LangfuseTurnEndHook = Arc<
    dyn Fn(peri_acp_types::session::AttemptTelemetryOutcome) -> Option<tokio::task::JoinHandle<()>>
        + Send
        + Sync,
>;

pub struct LangfuseHooks {
    /// turn 开始钩子（参数 = 本轮输入文本；泵任务开头调用，语义同
    /// `LangfuseTracer::on_turn_start`）。
    pub on_turn_start: Arc<dyn Fn(&str) + Send + Sync>,
    /// turn 结束钩子（参数 = 错误文本；pump_done 之后调用，返回 flush
    /// JoinHandle，由调用方 drop——fire-and-forget，不得阻塞管线）。
    pub on_turn_end: LangfuseTurnEndHook,
    /// 观测旁路 bridge 工厂（SubAgent 转发器 / EventBus forwarder 用）。
    pub bridge_factory: LangfuseBridgeFactory,
}

/// Session-scoped context shared across all executor pipeline functions.
///
/// Replaces `PromptExecutionContext`.
/// Fields grouped by subsystem for clarity.
///
/// L5：`Clone` 派生供 stage 装配注入闭包捕获；ACP 特有构造
/// （provider / peri_config / AgentPool / SessionManager / Controller）
/// 端口化为投影值 + 注入闭包 + [`SessionAccessPort`] / 事件端口，
/// ACP 宿主装配面（`host/prompt.rs` / `host/stdio/session/prompt_exec.rs`）
/// 在构造本结构时完成投影。
#[derive(Clone)]
#[allow(dead_code)]
pub struct SessionContext {
    // ── config: provider & global configuration（ACP 侧投影）───────────────
    pub cwd: String,
    /// provider 显示名（Langfuse bridge / 观测旁路用；原 `provider.display_name()`）。
    pub provider_name: String,
    /// provider 模型名（compact hooks 用；原 `provider.model_name()`）。
    pub provider_model_name: String,
    /// provider fingerprint（CachedLlmInstances 缓存键；原
    /// `session::agent_pool::fingerprint(&provider)`）。
    pub provider_fp: String,
    /// 生效上下文窗口（原 `provider.context_window()` / `context_1m()` 计算）。
    pub effective_context_window: u32,
    /// `turn.frozen=None` 时构造最小 snapshot 的语言回退。
    /// production stage/render/subagent 必须从 `FrozenSessionData` 派生语言。
    pub language: Option<String>,
    /// Compact 配置（`load_compact_config` 语义：unwrap_or_default + env
    /// overrides 每轮在宿主构造点应用——\[TRAP\] env 每轮重读，非 frozen）。
    pub compact_config: peri_acp_types::compact::CompactConfig,
    /// 主 LLM 缓存读取（AgentPool has_valid_cache + get_cached_llm 语义）。
    pub get_cached_llm: Option<Arc<dyn Fn() -> Option<CachedLlmInstances> + Send + Sync>>,
    /// fresh auxiliary model 构造（缓存缺失时；retry observer 烘焙在 ACP）。
    pub fresh_auxiliary_model: Option<Arc<dyn Fn() -> Arc<dyn peri_model::Model> + Send + Sync>>,
    /// LLM 缓存回写（AgentPool store_llm 语义）。
    pub store_llm: Option<Arc<dyn Fn(CachedLlmInstances) + Send + Sync>>,
    /// 会话级 retry 事件转发器（原 `pool.lock().retry_events`）。
    pub retry_events: Option<Arc<crate::session::retry_events::RetryEventForwarder>>,
    /// 主 LLM 构造（AgentPool 缓存 + RetryObserver 烘焙；stage 装配注入面）。
    pub primary_llm_factory: Option<Arc<dyn Fn() -> Arc<dyn peri_model::Model> + Send + Sync>>,
    /// auto-classifier 构造（cached 缺失时；stage 装配注入面）。
    pub auto_classifier_factory: Option<AutoClassifierFactory>,
    /// 子 agent LLM 工厂（支持 SubAgent LLM 缓存复用；stage 装配注入面）。
    pub subagent_llm_factory: Option<SubagentLlmFactory>,

    // ── session: session identity & transport ──────────────────────────────
    pub session_id: String,
    pub attempt_id: peri_acp_types::identity::AttemptId,
    pub user_input_mailbox: Option<Arc<crate::session::user_input_mailbox::UserInputMailbox>>,
    /// 会话级后台结果处理责任 owner（ACP 宿主跨 prompt 注入；None 时由本次执行
    /// 建立本地 owner，保证无宿主路径也有等价语义）。
    pub async_result_mailbox: Option<Arc<crate::session::async_result_mailbox::AsyncResultMailbox>>,
    /// 会话级后台异步摘要任务（ACP 宿主跨 prompt 注入；None 时本次执行新建本地 owner）。
    pub pending_compact: Option<Arc<crate::agent::stages::compact::PendingCompact>>,
    /// Host-owned runtime consumption evidence; never serialized or restored.
    pub compact_exposure:
        Arc<parking_lot::Mutex<crate::agent::compact_v2::exposure::ExposureLedger>>,
    pub cancel: AgentCancellationToken,
    pub broker: Arc<dyn UserInteractionBroker>,
    pub permission_mode: Arc<peri_acp_types::permission::SharedPermissionMode>,

    // ── infra: session-level infrastructure（原 session_manager/pool 端口化）─
    /// 会话定位端口（ACP `SessionManager` 实现；None = print mode / 无 session）。
    pub session_access: Option<Arc<dyn SessionAccessPort>>,
    /// 会话资源门面：transcript/subagent 的唯一会话行为入口（会话存储不再有第二个句柄）。
    pub session_resources: Option<Arc<dyn peri_acp_types::session_resources::SessionResources>>,
    /// 只读准入或无执行权的会话为 None——那时不得落任何 child。
    pub thread_id: Option<String>,

    // ── middleware: middleware chain resources ─────────────────────────────
    pub plugin_skill_roots: Vec<peri_acp_types::skills::SkillRoot>,
    pub plugin_loaded: Vec<peri_acp_types::plugin::LoadedPlugin>,
    pub hook_groups: Vec<Vec<peri_acp_types::hooks::RegisteredHook>>,
    pub cron_scheduler: Option<Arc<dyn peri_acp_types::cron::CronSchedulerPort>>,
    pub mcp_pool: Option<Arc<dyn peri_acp_types::ports::McpPoolPort>>,
    pub session_mcp_catalog: Option<Arc<dyn peri_acp_types::ports::SessionMcpCatalogPort>>,
    pub tool_search_index: Arc<dyn peri_acp_types::ports::ToolSearchPort>,
    /// Agent 候选目录端口（prompt 渲染 `{{available_agents}}` 经此访问；
    /// W5：实现是会话级 MCP Agent registry 的只读投影，不再扫盘）。
    pub agent_catalog: Arc<dyn peri_acp_types::ports::AgentCatalogPort>,
    pub shared_tools: Arc<
        parking_lot::RwLock<std::collections::BTreeMap<String, Arc<dyn crate::tools::BaseTool>>>,
    >,

    // ── 事件端口（原 controller；ACP 宿主适配 Controller）──────────────────
    /// 事件发射端口（`Controller::publish_event` 适配；补打 session_id/session_seq）。
    pub event_publisher: Arc<dyn peri_acp_types::event::EventPublisher>,
    /// 事件订阅工厂（`Controller::subscribe` 适配；每轮 pump spawn 时调用）。
    pub subscribe: Arc<dyn Fn() -> Box<dyn peri_acp_types::event::EventSubscriber> + Send + Sync>,

    // ── 命令拦截注入面（ACP 协议面）────────────────────────────────────────
    /// 命令注册表查找（ACP 协议面会话级注册表；返回 `ResolvedCommand`）。
    pub command_lookup: CommandLookupFn,
    /// compact 配置装载（`load_compact_config` 语义，含 env overrides，留 ACP）。
    pub compact_config_loader:
        Arc<dyn Fn() -> peri_acp_types::compact::CompactConfig + Send + Sync>,
    /// deferred 工具解析器（主 Agent 与后台 Agent 工具共享）。
    pub tool_invocation_resolver: Arc<dyn ToolInvocationResolver>,

    // ── turn: per-turn metadata ────────────────────────────────────────────
    pub session_start_source: Option<String>,

    /// 本轮 prompt RPC 的 requestId（TUI 提交时生成、随 `session/prompt`
    /// params 传入）。turn 结束（push_done → `session/update state_update idle`）时透传
    /// 回带，供 TUI 侧 stale `TurnInterrupted` 的 request_id 配对判定
    /// （Issue 2026-08-05）。缺失时由 `ExecutionNotifications::from_params`
    /// 生成 uuid；Immediate 命令经 `InterceptRequest` 继承该 id 并在命令
    /// Done 回带。仅无 RPC 绑定的构造路径（测试等）为 None——TUI 侧回退代际兜底。
    pub request_id: Option<String>,

    // ── transport: transport-aware flags ───────────────────────────────────
    pub allow_await_wake: bool,

    /// 内部 continuation 通知通道（ACP server session-scoped scheduler 注入）。
    ///
    /// `on_bg_complete` 闭包在 `router.route_bg_result` 之后发送
    /// [`ContinuationRequest`]；server 的 scheduler 原子 take 被取消 prompt
    /// 的标记后，通过同一 session execution path 执行一次 AsyncContinuation，
    /// 让父 agent 消费已 route 到 SessionInbox 的 deferred callback。
    /// None = 无 continuation 消费方（stdio / print mode）。
    pub continuation_notify: Option<tokio::sync::mpsc::UnboundedSender<ContinuationRequest>>,

    /// 防御性 frozen 构建器（turn.frozen=None 时的回落；ACP 宿主渲染面
    /// 构造——生产不可达，print mode 已走 session/new 构建，None 时回落
    /// 最小 FrozenSessionData）。
    pub frozen_fallback_builder: Option<FrozenFallbackBuilder>,
}

/// Per-turn data passed alongside [`SessionContext`] to [`run_session_loop`](crate::session::exec::executor::run_session_loop).
///
/// Separated from session-level fields to clarify lifecycle: these values are
/// specific to a single prompt invocation and are not reused across turns.
pub struct TurnInput {
    /// 事件出口（TUI 与 stdio 共用 TransportEventSink）。
    pub event_sink: Arc<dyn peri_acp_types::event::EventSink>,
    /// 用户本轮输入。
    pub content: MessageContent,
    /// 本轮随输入提交的插件选择（只含插件 ID）。
    ///
    /// 客户端不提交可信指引、URL 或 Loader 名称；Host 依据当前会话元数据生成指引，
    /// 选择只表达使用意图，不改变权限。
    pub plugin_selections: Vec<peri_acp_types::session::PluginSelection>,
    /// 内部异步续跑（bg 完成唤醒被取消的 turn）。
    ///
    /// 与 keepgoing（空白 user prompt = TUI 按钮"继续跑 loop"）语义隔离：
    /// - 不把空 user prompt 当 keepgoing（不触发空历史 keepgoing short-circuit）
    /// - 不写入空 human prompt（Phase 6 跳过 Prompt push，仅消费已 route 的
    ///   Defer/Info 消息）
    ///
    /// 唯一生产者为 ACP server 的 continuation scheduler（内部触发），
    /// 绝不来自 TUI kit bridge / SubmitRequest。
    pub continuation: bool,
    /// 会话级 frozen 数据（system prompt 稳定性锚点）。
    pub frozen: Option<FrozenSessionData>,
    /// 有效集合的持久化历史（`excluded` 正文不在其中）：Phase 5 只据此种入 own 区。
    ///
    /// 喂入已排除正文会把释放的原文重新变成活跃 own 历史——排除标记不在有效 flags 里。
    /// 完整 canonical 历史只从存储读取，不随执行输入传递。需要消息投影的消费方
    /// （keepgoing 判空、slash 命令）按需在短作用域内派生。
    pub history_payloads: Vec<peri_acp_types::store::PersistedPayload>,
    /// 上一轮 recall 注入项。
    pub incoming_recalls: Vec<String>,
    /// 后台任务结果（由 AsyncRouter 作为 Defer system reminder 投递）。
    pub bg_results: Vec<peri_acp_types::event::BackgroundTaskResult>,
    /// Langfuse 遥测注入面（None 表示禁用遥测）。
    pub langfuse: Option<LangfuseHooks>,
    /// stage 装配桥（ACP 宿主构造：捕获 SessionContext 投影 + Langfuse
    /// bridge factory，调用 ACP `stage_builder::build_stage_context`）。
    pub stage_build: StageBuildFn,
    /// EventBus forwarder 启动器（ACP 宿主持有 Langfuse bridge 构造；
    /// 参数 = event_handles / 主 agent_id / 事件消费闭包）。
    pub forwarder_launcher: ForwarderLauncherFn,
}

impl Debug for LangfuseHooks {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LangfuseHooks")
            .finish_non_exhaustive()
    }
}

impl Debug for SessionContext {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionContext")
            .field("cwd", &self.cwd)
            .field("provider_name", &self.provider_name)
            .field("provider_model_name", &self.provider_model_name)
            .field("provider_fp", &self.provider_fp)
            .field("effective_context_window", &self.effective_context_window)
            .field("language_present", &self.language.is_some())
            .field("get_cached_llm_present", &self.get_cached_llm.is_some())
            .field(
                "fresh_auxiliary_model_present",
                &self.fresh_auxiliary_model.is_some(),
            )
            .field("store_llm_present", &self.store_llm.is_some())
            .field("retry_events_present", &self.retry_events.is_some())
            .field(
                "primary_llm_factory_present",
                &self.primary_llm_factory.is_some(),
            )
            .field(
                "auto_classifier_factory_present",
                &self.auto_classifier_factory.is_some(),
            )
            .field(
                "subagent_llm_factory_present",
                &self.subagent_llm_factory.is_some(),
            )
            .field("session_id", &self.session_id)
            .field(
                "user_input_mailbox_present",
                &self.user_input_mailbox.is_some(),
            )
            .field(
                "async_result_mailbox_present",
                &self.async_result_mailbox.is_some(),
            )
            .field("pending_compact_present", &self.pending_compact.is_some())
            .field("session_access_present", &self.session_access.is_some())
            .field(
                "session_resources_present",
                &self.session_resources.is_some(),
            )
            .field("thread_id_present", &self.thread_id.is_some())
            .field("plugin_skill_roots_len", &self.plugin_skill_roots.len())
            .field("plugin_loaded_len", &self.plugin_loaded.len())
            .field("hook_groups_len", &self.hook_groups.len())
            .field("cron_scheduler_present", &self.cron_scheduler.is_some())
            .field("mcp_pool_present", &self.mcp_pool.is_some())
            .field(
                "session_mcp_catalog_present",
                &self.session_mcp_catalog.is_some(),
            )
            .field(
                "session_start_source_present",
                &self.session_start_source.is_some(),
            )
            .field("request_id_present", &self.request_id.is_some())
            .field("allow_await_wake", &self.allow_await_wake)
            .field(
                "continuation_notify_present",
                &self.continuation_notify.is_some(),
            )
            .field(
                "frozen_fallback_builder_present",
                &self.frozen_fallback_builder.is_some(),
            )
            .finish_non_exhaustive()
    }
}

impl Debug for TurnInput {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("TurnInput")
            .field("continuation", &self.continuation)
            .field("frozen_present", &self.frozen.is_some())
            .field("history_payloads_len", &self.history_payloads.len())
            .field("incoming_recalls_len", &self.incoming_recalls.len())
            .field("bg_results_len", &self.bg_results.len())
            .field("langfuse_present", &self.langfuse.is_some())
            .finish_non_exhaustive()
    }
}
