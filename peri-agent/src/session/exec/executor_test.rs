//! executor.rs 单元测试（L5：自 `peri-acp/src/host/exec/executor_test.rs` 随迁）。
//!
//! 归属说明：keepgoing 判定三例 + keepgoing 短路 push_done（TRAP）+
//! request_id 透传随 `run_session_loop` 迁入本 crate（ARC-KEEPGOING-001
//! 契约测试）；完整装配路径测试（continuation / turn 终态唯一 / frozen
//! 渲染）留在 ACP 宿主侧（`host/executor_flow_test.rs`——stage 装配注入面
//! 在 ACP，测试经宿主构造点注入真实 stage_build 桥）。
//!
//! Mock 命名约定：`make_` 前缀（函数），`Mock` 前缀（结构体）。

use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;

use async_trait::async_trait;
use peri_acp_types::event::EventMessage;
use peri_acp_types::event::EventPublisher;
use peri_acp_types::event::EventSink;
use peri_acp_types::event::EventSubscriber;
use peri_acp_types::event::ExecutorEvent;
use peri_acp_types::event::SubscriptionError;
use peri_acp_types::interaction::InteractionContext;
use peri_acp_types::interaction::InteractionResponse;
use peri_acp_types::interaction::TrustedInteractionOwner;
use peri_acp_types::interaction::UserInteractionBroker;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::ContentBlock;
use peri_acp_types::messages::ImageSource;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::permission::PermissionMode;
use peri_acp_types::permission::SharedPermissionMode;
use peri_acp_types::ports::AgentCatalogPort;
use peri_acp_types::ports::ToolSearchPort;
use peri_acp_types::runtime::UnstampedEvent;
use tokio_util::sync::CancellationToken as AgentCancellationToken;

use peri_acp_types::event::BackgroundTaskResult;
use peri_acp_types::session::{MessageQueue, SessionAccessPort, SessionInbox};

use crate::session::exec::executor::context::FrozenSessionData;
use crate::session::exec::executor::context::SessionContext;
use crate::session::exec::executor::context::TurnInput;
use crate::session::exec::executor_helpers::ForwarderLauncherFn;
use crate::session::exec::executor_helpers::StageBuildFn;
use crate::tools::DirectToolInvocationResolver;
use peri_acp_types::command::PromptStopReason;

// ── Mock EventSink ─────────────────────────────────────────────────────────

/// Mock EventSink，记录所有 push_done 调用（含 request_id）。
struct MockEventSink {
    push_done_count: Mutex<usize>,
    push_done_request_ids: Mutex<Vec<Option<String>>>,
    push_done_stop_reasons: Mutex<Vec<String>>,
    pushed_events: Mutex<Vec<String>>,
}

impl MockEventSink {
    fn new() -> Self {
        Self {
            push_done_count: Mutex::new(0),
            push_done_request_ids: Mutex::new(Vec::new()),
            push_done_stop_reasons: Mutex::new(Vec::new()),
            pushed_events: Mutex::new(Vec::new()),
        }
    }

    fn push_done_count(&self) -> usize {
        *self
            .push_done_count
            .lock()
            .expect("self push done count mutex must remain unpoisoned throughout the test")
    }

    fn last_push_done_request_id(&self) -> Option<String> {
        self.push_done_request_ids
            .lock()
            .expect("self push done request ids mutex must remain unpoisoned throughout the test")
            .last()
            .cloned()
            .flatten()
    }

    fn last_push_done_stop_reason(&self) -> Option<String> {
        self.push_done_stop_reasons
            .lock()
            .expect("self push done stop reasons mutex must remain unpoisoned throughout the test")
            .last()
            .cloned()
    }
}

#[async_trait]
impl EventSink for MockEventSink {
    async fn push_event(
        &self,
        _session_id: &str,
        event: &ExecutorEvent,
        _context_window: u32,
    ) -> Result<(), peri_acp_types::event::EventSinkError> {
        let json = serde_json::to_string(event).unwrap_or_default();
        self.pushed_events
            .lock()
            .expect("self pushed events mutex must remain unpoisoned throughout the test")
            .push(json);
        Ok(())
    }

    async fn push_done(&self, _session_id: &str, stop_reason: &str, request_id: Option<&str>) {
        *self
            .push_done_count
            .lock()
            .expect("self push done count mutex must remain unpoisoned throughout the test") += 1;
        self.push_done_request_ids
            .lock()
            .expect("self push done request ids mutex must remain unpoisoned throughout the test")
            .push(request_id.map(String::from));
        self.push_done_stop_reasons
            .lock()
            .expect("self push done stop reasons mutex must remain unpoisoned throughout the test")
            .push(stop_reason.to_string());
    }
}

/// 空操作 broker：短路路径不会触发任何交互，仅满足 SessionContext 构造。
struct NoopBroker;

#[async_trait]
impl UserInteractionBroker for NoopBroker {
    async fn request(
        &self,
        _owner: TrustedInteractionOwner,
        _ctx: InteractionContext,
    ) -> InteractionResponse {
        InteractionResponse::Rejected
    }
}

// ── Mock 端口（短路路径不调用，仅满足 SessionContext 构造）───────────────

struct NoopEventPublisher;

impl EventPublisher for NoopEventPublisher {
    fn publish_event(
        &self,
        _session_id: &str,
        _source: &UnstampedEvent,
        _event: ExecutorEvent,
    ) -> Option<peri_acp_types::identity::SessionSeq> {
        None
    }
}

struct NoopSubscriber;

#[async_trait]
impl EventSubscriber for NoopSubscriber {
    async fn recv(&mut self) -> Result<EventMessage, SubscriptionError> {
        // 测试泵：永不产生事件。pump 的 biased select 会先 poll 本分支，
        // 必须返回 pending（而非 unreachable）——agent 管线路径（Inject/
        // PassThrough）会 spawn pump，select 另一分支（channel 关闭）就绪
        // 时自然退出。
        std::future::pending().await
    }

    fn try_recv(&mut self) -> Result<Option<EventMessage>, SubscriptionError> {
        Ok(None)
    }
}

struct NoopSkills;

impl AgentCatalogPort for NoopSkills {
    fn catalog(&self, _include_builtin: bool) -> Vec<peri_acp_types::agents::AgentCatalogEntry> {
        Vec::new()
    }
}

struct NoopToolSearch;

impl ToolSearchPort for NoopToolSearch {}

/// 占位 stage 装配桥（短路路径不调用；满足 TurnInput 类型——被调用即测试失败）。
fn noop_stage_build() -> StageBuildFn {
    Arc::new(|_sbr| unreachable!("short-circuit path never builds stage"))
}

/// 占位 forwarder 启动器（短路路径不调用；满足 TurnInput 类型）。
fn noop_forwarder() -> ForwarderLauncherFn {
    Arc::new(|_handles, _agent_id, _on_event| tokio::spawn(async {}))
}

/// 构造预取消 stage，并记录 executor 传入的完整 frozen snapshot。
fn make_recording_cancelled_stage(
    calls: Arc<AtomicUsize>,
    recorded: Arc<Mutex<Option<FrozenSessionData>>>,
) -> StageBuildFn {
    use peri_acp_types::event_v2::EventBus;

    use crate::agent::stages::StageContext;
    use crate::session::exec::stage_builder::V2AgentOutput;
    use crate::session::Session;

    Arc::new(move |sbr| {
        calls.fetch_add(1, Ordering::SeqCst);
        *recorded
            .lock()
            .expect("recorded lock mutex must remain unpoisoned throughout the test") =
            Some(sbr.frozen_session.clone());
        let session = Session::new(
            Arc::from("/tmp"),
            sbr.frozen_session.v2_frozen().clone(),
            None,
        );
        let turn = session.start_attempt();
        turn.cancel_token.cancel();
        let (bus, handles) = EventBus::new(Default::default());
        let context = StageContext::builder(turn, session.transcript(), session.queue().clone())
            .with_event_bus(Arc::new(bus))
            .build();
        let (_todo_tx, todo_rx) = tokio::sync::mpsc::channel(8);
        let (_bg_tx, bg_event_rx) = tokio::sync::mpsc::unbounded_channel();
        Ok((
            V2AgentOutput {
                context,
                session,
                event_handles: handles,
                todo_rx,
                bg_event_rx,
            },
            None,
        ))
    })
}

// ── Helper 工厂函数 ─────────────────────────────────────────────────────────

/// 构造最小 SessionContext（keepgoing 短路路径只用到 session_id，其余字段给默认值）。
fn make_session_context(session_id: &str) -> SessionContext {
    SessionContext {
        cwd: "/tmp".to_string(),
        provider_name: "test-provider".to_string(),
        provider_model_name: "test-model".to_string(),
        provider_fp: "test:model".to_string(),
        effective_context_window: 200_000,
        language: None,
        compact_config: Default::default(),
        get_cached_llm: None,
        fresh_auxiliary_model: None,
        store_llm: None,
        retry_events: None,
        primary_llm_factory: None,
        auto_classifier_factory: None,
        subagent_llm_factory: None,
        session_id: session_id.to_string(),
        attempt_id: peri_acp_types::identity::AttemptId::new(),
        user_input_mailbox: None,
        async_result_mailbox: None,
        pending_compact: None,
        compact_exposure: Arc::default(),
        cancel: AgentCancellationToken::new(),
        broker: Arc::new(NoopBroker),
        permission_mode: SharedPermissionMode::new(PermissionMode::Bypass),
        session_access: None,
        session_resources: None,
        thread_id: None,
        plugin_skill_roots: vec![],
        plugin_loaded: vec![],
        hook_groups: vec![],
        cron_scheduler: None,
        mcp_pool: None,
        session_mcp_catalog: None,
        tool_search_index: Arc::new(NoopToolSearch),
        shared_tools: Arc::new(parking_lot::RwLock::new(Default::default())),
        agent_catalog: Arc::new(NoopSkills),
        event_publisher: Arc::new(NoopEventPublisher),
        subscribe: Arc::new(|| Box::new(NoopSubscriber)),
        command_lookup: Arc::new(|_| None),
        compact_config_loader: Arc::new(Default::default),
        tool_invocation_resolver: Arc::new(DirectToolInvocationResolver),
        session_start_source: None,
        request_id: None,
        allow_await_wake: false,
        continuation_notify: None,
        frozen_fallback_builder: None,
    }
}

/// 构造基础 TurnInput（短路路径用；调用方可覆盖字段）。
fn make_turn_input(
    event_sink: Arc<dyn EventSink>,
    content: MessageContent,
    continuation: bool,
    history: Vec<BaseMessage>,
) -> TurnInput {
    TurnInput {
        event_sink,
        content,
        plugin_selections: vec![],
        continuation,
        frozen: None,
        history_payloads: history
            .iter()
            .cloned()
            .map(peri_acp_types::store::PersistedPayload::Message)
            .collect(),
        incoming_recalls: vec![],
        bg_results: vec![],
        langfuse: None,
        stage_build: noop_stage_build(),
        forwarder_launcher: noop_forwarder(),
    }
}

/// 只提供 v2 MessageQueue 的访问端口：用于注入入队失败的会话级 MQ。
struct FailingQueueAccess {
    queue: MessageQueue,
}

impl SessionAccessPort for FailingQueueAccess {
    fn v2_message_queue(&self, _session_id: &str) -> Option<MessageQueue> {
        Some(self.queue.clone())
    }

    fn session_inbox(&self, _session_id: &str) -> Option<Arc<SessionInbox>> {
        None
    }

    fn idle_suspended_flag(&self, _session_id: &str) -> Option<Arc<std::sync::atomic::AtomicBool>> {
        None
    }

    fn task_manager(
        &self,
        _session_id: &str,
    ) -> Option<Arc<dyn peri_acp_types::tasks::TaskManager>> {
        None
    }

    fn goal_controller(
        &self,
        _session_id: &str,
    ) -> Option<Arc<dyn peri_acp_types::goal::GoalController>> {
        None
    }

    fn register_runtime(
        &self,
        _session_id: &str,
    ) -> Option<peri_acp_types::frozen::RegisterRuntimeFn> {
        None
    }

    fn deregister_runtime(
        &self,
        _session_id: &str,
    ) -> Option<peri_acp_types::frozen::DeregisterRuntimeFn> {
        None
    }

    fn cancel_cascade_children(&self, _session_id: &str) {}

    fn cron_bridge_for(&self, _session_id: &str) -> bool {
        false
    }
}

/// [回归] `bg_results` 没有第二次投递机会：注入失败必须以本轮失败结束，
/// 不能只留日志后继续当作成功。
#[tokio::test]
async fn bg_result_injection_failure_fails_the_turn() {
    let session = crate::session::test_resources::TestSession::open().await;
    let read_only = session.read_only_resources().await;
    let queue = MessageQueue::bind(read_only, session.thread_id());
    let mut ctx = make_session_context("bg-injection-failure");
    ctx.session_access = Some(Arc::new(FailingQueueAccess { queue }));

    let sink = Arc::new(MockEventSink::new());
    let mut turn = make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text("继续"),
        false,
        vec![],
    );
    turn.bg_results = vec![BackgroundTaskResult {
        task_id: "bg-injection-task".into(),
        agent_name: "test-agent".into(),
        prompt_summary: "test".into(),
        success: true,
        output: "done".into(),
        tool_calls_count: 0,
        duration_ms: 1,
        timed_out: false,
        child_thread_id: None,
        subagent_failure: None,
        shell_output: None,
    }];

    let result = crate::session::exec::executor::run_session_loop(ctx, turn).await;

    assert!(!result.ok, "注入失败不得静默成功");
    let failure = result.failure.expect("本轮必须携带失败事实");
    assert!(
        failure.public_message.contains("bg-injection-task"),
        "失败信息必须带 task_id: {}",
        failure.public_message
    );
    assert_eq!(sink.last_push_done_stop_reason().as_deref(), Some("error"));
}

/// [回归测试] turn 缺少 frozen 时，fallback builder 产出的完整 snapshot
/// 必须原样进入唯一 stage request，不能再拆成会丢失 language/meta 的 legacy 字段。
#[tokio::test]
async fn test_missing_frozen_builder_snapshot_reaches_cancelled_stage_once() {
    use crate::session::FrozenContext;
    use peri_acp_types::meta_harness::MetaHarnessState;

    let builder_calls = Arc::new(AtomicUsize::new(0));
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(None));
    let mut ctx = make_session_context("fallback-builder");
    let builder_counter = Arc::clone(&builder_calls);
    ctx.frozen_fallback_builder = Some(Arc::new(move |_cwd, _language| {
        builder_counter.fetch_add(1, Ordering::SeqCst);
        let mut meta = MetaHarnessState::default();
        meta.disabled_middlewares.insert("SkillsMiddleware".into());
        meta.built_in_subagents_enabled = false;
        FrozenSessionData::from_frozen_parts(
            FrozenContext::builder()
                .system_prompt("fallback-system")
                .claude_md("fallback-claude")
                .skill_summary("fallback-skills")
                .date("2026-08-25")
                .language(Some("zh-CN"))
                .meta_harness(meta)
                .build(),
            Some(Arc::from("fallback-local")),
        )
    }));
    let sink = Arc::new(MockEventSink::new());
    let mut turn = make_turn_input(
        sink as Arc<dyn EventSink>,
        MessageContent::text("run"),
        false,
        vec![],
    );
    turn.stage_build =
        make_recording_cancelled_stage(Arc::clone(&stage_calls), Arc::clone(&recorded));

    let result = crate::session::exec::executor::run_session_loop(ctx, turn).await;

    assert_eq!(result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(builder_calls.load(Ordering::SeqCst), 1);
    assert_eq!(stage_calls.load(Ordering::SeqCst), 1);
    let snapshot = recorded
        .lock()
        .expect("recorded lock mutex must remain unpoisoned throughout the test")
        .clone()
        .expect("stage 收到 snapshot");
    assert_eq!(snapshot.system_prompt(), "fallback-system");
    assert_eq!(snapshot.claude_md(), Some("fallback-claude"));
    assert_eq!(snapshot.claude_local_md(), Some("fallback-local"));
    assert_eq!(snapshot.skill_summary(), Some("fallback-skills"));
    assert_eq!(snapshot.date(), "2026-08-25");
    assert_eq!(snapshot.language(), Some("zh-CN"));
    assert!(snapshot
        .meta_harness()
        .disabled_middlewares
        .contains("SkillsMiddleware"));
    assert!(!snapshot.meta_harness().built_in_subagents_enabled);
}

/// [回归测试] builder 也缺失时仍先形成完整 FrozenSessionData，再走同一 stage
/// interface；语言只在这个防御性分支从 SessionContext 回退。
#[tokio::test]
async fn test_missing_frozen_without_builder_builds_complete_snapshot_for_cancelled_stage_once() {
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(None));
    let mut ctx = make_session_context("fallback-minimal");
    ctx.language = Some("fr-FR".into());
    let sink = Arc::new(MockEventSink::new());
    let mut turn = make_turn_input(
        sink as Arc<dyn EventSink>,
        MessageContent::text("run"),
        false,
        vec![],
    );
    turn.stage_build =
        make_recording_cancelled_stage(Arc::clone(&stage_calls), Arc::clone(&recorded));

    let result = crate::session::exec::executor::run_session_loop(ctx, turn).await;

    assert_eq!(result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(stage_calls.load(Ordering::SeqCst), 1);
    let snapshot = recorded
        .lock()
        .expect("recorded lock mutex must remain unpoisoned throughout the test")
        .clone()
        .expect("stage 收到 snapshot");
    assert_eq!(snapshot.system_prompt(), "");
    assert_eq!(snapshot.claude_md(), None);
    assert_eq!(snapshot.claude_local_md(), None);
    assert_eq!(snapshot.skill_summary(), None);
    assert_eq!(snapshot.language(), Some("fr-FR"));
    assert_eq!(snapshot.date().len(), 10, "日期必须保持 YYYY-MM-DD 结构");
    assert_eq!(snapshot.date().as_bytes()[4], b'-');
    assert_eq!(snapshot.date().as_bytes()[7], b'-');
    assert_eq!(snapshot.meta_harness(), &Default::default());
}

#[tokio::test]
async fn test_user_input_keepgoing_with_empty_history_reaches_stage_for_resumed_queue() {
    use crate::session::user_input_mailbox::UserInputMailbox;
    use peri_acp_types::session::{EnqueueUserInputRequest, MessageQueue, SessionInbox};
    let stage_calls = Arc::new(AtomicUsize::new(0));
    let recorded = Arc::new(Mutex::new(None));
    let mut context = make_session_context("queued-keepgoing");
    let mailbox = UserInputMailbox::new(
        "queued-keepgoing".into(),
        Arc::new(SessionInbox::new(Arc::new(MessageQueue::new()))),
        Arc::new(|_| {}),
    );
    mailbox
        .enqueue_sync(&EnqueueUserInputRequest {
            session_id: "queued-keepgoing".into(),
            generation: mailbox.generation().into(),
            command_id: "enqueue".into(),
            input_id: uuid::Uuid::now_v7().to_string(),
            content: MessageContent::text("首条输入尚未领取"),
            original_draft: "首条输入尚未领取".into(),
            plugin_selections: Vec::new(),
        })
        .expect("the enqueue sync fixture result is required for this assertion");
    mailbox.stop_sync();
    mailbox
        .attach_external_attempt_sync(AgentCancellationToken::new(), true)
        .expect("the attach external attempt sync fixture result is required for this assertion");
    context.user_input_mailbox = Some(mailbox);
    let sink = Arc::new(MockEventSink::new());
    let mut turn = make_turn_input(
        sink as Arc<dyn EventSink>,
        MessageContent::text(""),
        false,
        vec![],
    );
    turn.stage_build = make_recording_cancelled_stage(stage_calls.clone(), recorded);
    let result = crate::session::exec::executor::run_session_loop(context, turn).await;
    assert_eq!(
        stage_calls.load(Ordering::SeqCst),
        1,
        "恢复已排队输入时，空历史不能触发无内容短路"
    );
    assert_eq!(
        result.stop_reason,
        PromptStopReason::Cancelled,
        "应进入已设置取消的真实 stage，而不是假成功"
    );
}
include!("executor_keepgoing_cases_test.rs");

// ── run_session_loop: 命令拦截三态分发（Phase 5 Step 6）─────────────────────
//
// 三态：Handled → 短路返回（agent 不构建，stage_build 哨兵不被调用）；
// Inject / PassThrough → 走 agent 管线（管线分发核心断言在
// executor_helpers_test 的 intercept_immediate_command 层，本层测可端到端
// 验证的短路分支；noop_stage_build 被调用即 panic——见 noop_stage_build 注释）。

/// 构造「命中 Done handler」的 command_lookup（/compact 形态，恒 Done）。
fn done_command_lookup() -> crate::session::exec::executor_helpers::CommandLookupFn {
    use peri_acp_types::command::command_route::{
        CommandEntryKind, CommandLifecycle, CommandProvenance, CommandSource, RouteEntry,
    };
    use peri_acp_types::command::{CommandHandler, CommandOutcome, CommandResult, ResolvedCommand};
    struct DoneHandler;
    #[async_trait]
    impl CommandHandler for DoneHandler {
        async fn execute(&self, ctx: peri_acp_types::command::CommandContext) -> CommandOutcome {
            CommandOutcome::Done(CommandResult {
                messages: ctx.history,
                stop_reason: PromptStopReason::EndTurn,
                feedback: None,
            })
        }
    }
    Arc::new(move |text: &str| {
        if text == "compact" {
            Some(ResolvedCommand {
                entry: Arc::new(RouteEntry {
                    fullname: "core:compact".to_string(),
                    aliases: vec![],
                    description: "compact for executor dispatch test".to_string(),
                    kind: CommandEntryKind::Command,
                    category: None,
                    args_schema: None,
                    handler: Arc::new(DoneHandler),
                    provenance: CommandProvenance {
                        source: CommandSource::Core,
                        lifecycle: CommandLifecycle::Connected,
                    },
                }),
                args: String::new(),
            })
        } else {
            None
        }
    })
}

/// Handled 分发：拦截命中 → run_session_loop 短路返回（ok / EndTurn），
/// push_done 恰好一次，且不构建 agent（stage_build 哨兵不被调用——noop
/// stage_build 被调用即 panic）。
#[tokio::test]
async fn test_run_session_loop_intercept_handled_short_circuits() {
    // Arrange
    let mock_sink = Arc::new(MockEventSink::new());
    let mut ctx = make_session_context("test-session");
    ctx.command_lookup = done_command_lookup();
    let turn = make_turn_input(
        Arc::clone(&mock_sink) as Arc<dyn EventSink>,
        MessageContent::text("/compact"),
        false,
        vec![BaseMessage::human("hello")],
    );

    // Act
    let result = crate::session::exec::executor::run_session_loop(ctx, turn).await;

    // Assert：短路返回，agent 不构建
    assert!(result.ok, "Handled 分发应 ok=true");
    assert_eq!(result.stop_reason, PromptStopReason::EndTurn);
    assert_eq!(
        mock_sink.push_done_count(),
        1,
        "Handled 分发必须 push_done 一次（TRAP 守护）"
    );
    assert!(
        result.recall_items.is_empty(),
        "Handled 分发不应产生 recall items"
    );
}

/// cancel 分发：外层 cancel 已触发 + handler pending → 拦截层
/// Handled(Cancelled)，run_session_loop 短路返回 Cancelled + push_done。
#[tokio::test]
async fn test_run_session_loop_intercept_cancel_returns_cancelled() {
    // Arrange
    use peri_acp_types::command::command_route::{
        CommandEntryKind, CommandLifecycle, CommandProvenance, CommandSource, RouteEntry,
    };
    use peri_acp_types::command::{CommandHandler, CommandOutcome, ResolvedCommand};
    struct PendingHandler;
    #[async_trait]
    impl CommandHandler for PendingHandler {
        async fn execute(&self, _ctx: peri_acp_types::command::CommandContext) -> CommandOutcome {
            std::future::pending::<()>().await;
            unreachable!("pending 永不返回");
        }
    }
    let lookup: crate::session::exec::executor_helpers::CommandLookupFn = Arc::new(|text: &str| {
        if text == "compact" {
            Some(ResolvedCommand {
                entry: Arc::new(RouteEntry {
                    fullname: "core:compact".to_string(),
                    aliases: vec![],
                    description: "compact for executor cancel test".to_string(),
                    kind: CommandEntryKind::Command,
                    category: None,
                    args_schema: None,
                    handler: Arc::new(PendingHandler),
                    provenance: CommandProvenance {
                        source: CommandSource::Core,
                        lifecycle: CommandLifecycle::Connected,
                    },
                }),
                args: String::new(),
            })
        } else {
            None
        }
    });

    let mock_sink = Arc::new(MockEventSink::new());
    let mut ctx = make_session_context("test-session");
    ctx.command_lookup = lookup;
    ctx.cancel.cancel();
    let turn = make_turn_input(
        Arc::clone(&mock_sink) as Arc<dyn EventSink>,
        MessageContent::text("/compact"),
        false,
        vec![BaseMessage::human("hello")],
    );

    // Act
    let result = crate::session::exec::executor::run_session_loop(ctx, turn).await;

    // Assert：cancel 分支 → Cancelled + history 原样 + push_done
    assert!(result.ok);
    assert_eq!(result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(result.messages.len(), 1, "cancel 应返回原样 history");
    assert_eq!(
        mock_sink.push_done_count(),
        1,
        "cancel 分发必须 push_done 一次（TRAP 守护）"
    );
}

/// Inject 分发（Phase 5 Step 6）：拦截命中返回 `Inject` 的 handler →
/// run_session_loop **不短路**——注入文本经 `AgentInput::blocks` 进入 agent
/// 管线（stage_build 被调用、v2 queue 收到注入文本），pump 正常收尾
/// （push_done 恰好一次）。与 Handled 分发（短路、不构建 agent）成对。
///
/// 管线端到端：stage_build 哨兵返回「turn 已取消」的最小 V2AgentOutput——
/// run_react_loop 首轮检查 `turn.is_cancelled()` 立即 `Interrupted`，管线
/// 以 Cancelled 收尾，无需真实 LLM。
#[tokio::test]
async fn test_run_session_loop_intercept_inject_enters_agent_pipeline() {
    use peri_acp_types::command::command_route::{
        CommandEntryKind, CommandLifecycle, CommandProvenance, CommandSource, RouteEntry,
    };
    use peri_acp_types::command::{CommandHandler, CommandOutcome, ResolvedCommand};
    use peri_acp_types::event_v2::EventBus;
    use peri_acp_types::session::{MessageKind, MessageSource as V2MessageSource};

    use crate::agent::stages::StageContext;
    use crate::session::exec::stage_builder::V2AgentOutput;
    use crate::session::{FrozenContext, Session};

    // Arrange：命中返回 Inject 的 handler（/inject 形态，恒 Inject）。
    struct InjectHandler;
    #[async_trait]
    impl CommandHandler for InjectHandler {
        async fn execute(&self, _ctx: peri_acp_types::command::CommandContext) -> CommandOutcome {
            CommandOutcome::Inject("/skill tdd".to_string())
        }
    }
    let lookup: crate::session::exec::executor_helpers::CommandLookupFn = Arc::new(|text: &str| {
        if text == "inject" {
            Some(ResolvedCommand {
                entry: Arc::new(RouteEntry {
                    fullname: "core:inject".to_string(),
                    aliases: vec![],
                    description: "inject for executor dispatch test".to_string(),
                    kind: CommandEntryKind::Command,
                    category: None,
                    args_schema: None,
                    handler: Arc::new(InjectHandler),
                    provenance: CommandProvenance {
                        source: CommandSource::Core,
                        lifecycle: CommandLifecycle::Connected,
                    },
                }),
                args: String::new(),
            })
        } else {
            None
        }
    });

    // stage_build 哨兵：记录调用次数 + 返回「turn 已取消」的最小
    // V2AgentOutput（run_react_loop 立即 Interrupted，无需真实 LLM）。
    let stage_build_calls = Arc::new(Mutex::new(0usize));
    let build_calls = Arc::clone(&stage_build_calls);
    let session_for_build = Session::new(Arc::from("/tmp"), FrozenContext::builder().build(), None);
    let session_arc = Arc::clone(&session_for_build);
    let stage_build: StageBuildFn = Arc::new(move |_sbr| {
        *build_calls
            .lock()
            .expect("build calls lock mutex must remain unpoisoned throughout the test") += 1;
        let turn = session_for_build.start_attempt();
        turn.cancel_token.cancel(); // 首轮 is_cancelled() → 立即 Interrupted
        let (bus, handles) = EventBus::new(Default::default());
        let ctx = StageContext::builder(
            turn,
            session_for_build.transcript(),
            session_for_build.queue().clone(),
        )
        .with_event_bus(Arc::new(bus))
        .build();
        let (_todo_tx, todo_rx) = tokio::sync::mpsc::channel(8);
        let (_bg_tx, bg_event_rx) = tokio::sync::mpsc::unbounded_channel();
        Ok((
            V2AgentOutput {
                context: ctx,
                session: Arc::clone(&session_for_build),
                event_handles: handles,
                todo_rx,
                bg_event_rx,
            },
            None,
        ))
    });

    let mock_sink = Arc::new(MockEventSink::new());
    let mut ctx = make_session_context("test-session");
    ctx.command_lookup = lookup;
    let first_image = ContentBlock::image_base64("image/png", "iVBORw0KGgo=");
    let second_image = ContentBlock::image_base64("image/png", "AAAA");
    let mut turn = make_turn_input(
        Arc::clone(&mock_sink) as Arc<dyn EventSink>,
        MessageContent::blocks(vec![
            ContentBlock::text("/inject"),
            first_image.clone(),
            second_image.clone(),
        ]),
        false,
        vec![BaseMessage::human("hello")],
    );
    turn.stage_build = stage_build;

    // Act
    let result = crate::session::exec::executor::run_session_loop(ctx, turn).await;

    // Assert：Inject 不短路——agent 管线被构建，注入文本进 v2 queue。
    assert_eq!(
        *stage_build_calls
            .lock()
            .expect("stage build calls lock mutex must remain unpoisoned throughout the test"),
        1,
        "Inject 分发必须构建 agent 管线（stage_build 被调用一次）"
    );
    let queued = session_arc.queue().drain_all_sync();
    let injected = queued.iter().find(|q| q.kind == MessageKind::Prompt);
    assert!(
        matches!(injected, Some(q) if q.message().expect("the fixture entry must contain a message payload").content().contains("/skill tdd")),
        "注入文本必须经 AgentInput::blocks 进入 agent 管线，实际: {:?}",
        injected.map(|q| q
            .message()
            .expect("the fixture entry must contain a message payload")
            .content())
    );
    assert!(
        matches!(injected, Some(q) if q.source == V2MessageSource::UserInput),
        "注入消息来源应为 UserInput"
    );
    assert!(
        matches!(
            injected,
            Some(q)
                if q.message()
                    .expect("the fixture entry must contain a message payload")
                    .content_blocks()
                    == vec![
                        ContentBlock::text("/skill tdd"),
                        first_image.clone(),
                        second_image.clone(),
                    ]
        ),
        "Inject 只替换文本：注入文本后的消息仍须携带原消息的非文本块（保持原顺序）"
    );
    // 管线以 Interrupted(Cancelled) 收尾（哨兵 turn 已取消）；pump 正常收尾
    // 恰好一次 push_done（agent pump 负责，拦截层不 push）。
    assert!(!result.ok, "Interrupted 应 ok=false");
    assert_eq!(result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(
        mock_sink.push_done_count(),
        1,
        "Inject 分发不 push_done 于拦截层，pump 收尾恰好一次（TRAP 守护）"
    );
}

#[test]
fn test_injected_message_content_preserves_non_text_blocks() {
    let first_image = ContentBlock::image_base64("image/png", "AAAA");
    let second_image = ContentBlock::image_base64("image/png", "BBBB");
    let original = MessageContent::blocks(vec![
        first_image.clone(),
        ContentBlock::text("/fix-bug 看下这张图"),
        second_image.clone(),
    ]);
    assert_eq!(
        super::session_executor::injected_message_content(
            &original,
            "<goal-message>Loop: 看下这张图</goal-message>".to_string()
        ),
        MessageContent::blocks(vec![
            first_image.clone(),
            ContentBlock::text("<goal-message>Loop: 看下这张图</goal-message>"),
            second_image.clone(),
        ])
    );
    assert_eq!(
        super::session_executor::injected_message_content(
            &MessageContent::text("/fix-bug"),
            "/skill tdd".to_string()
        ),
        MessageContent::text("/skill tdd")
    );
    assert_eq!(
        super::session_executor::injected_message_content(
            &MessageContent::blocks(vec![
                first_image.clone(),
                ContentBlock::text("/fix-bug"),
                second_image.clone(),
            ]),
            String::new()
        ),
        MessageContent::blocks(vec![first_image.clone(), second_image.clone()])
    );
}

#[tokio::test]
async fn test_main_agent_history_is_seeded_as_compactable_own_region() {
    use peri_acp_types::event_v2::EventBus;

    use crate::agent::stages::StageContext;
    use crate::session::exec::stage_builder::V2AgentOutput;
    use crate::session::{FrozenContext, Session};

    let session = Session::new(Arc::from("/tmp"), FrozenContext::builder().build(), None);
    let inspected_session = Arc::clone(&session);
    let stage_build: StageBuildFn = Arc::new(move |_sbr| {
        let turn = session.start_attempt();
        turn.cancel_token.cancel();
        let (bus, handles) = EventBus::new(Default::default());
        let context = StageContext::builder(turn, session.transcript(), session.queue().clone())
            .with_event_bus(Arc::new(bus))
            .build();
        let (_todo_tx, todo_rx) = tokio::sync::mpsc::channel(8);
        let (_bg_tx, bg_event_rx) = tokio::sync::mpsc::unbounded_channel();
        Ok((
            V2AgentOutput {
                context,
                session: Arc::clone(&session),
                event_handles: handles,
                todo_rx,
                bg_event_rx,
            },
            None,
        ))
    });
    let history = vec![
        BaseMessage::human("previous turn question"),
        BaseMessage::ai("previous turn answer"),
    ];
    let sink = Arc::new(MockEventSink::new());
    let mut turn = make_turn_input(
        Arc::clone(&sink) as Arc<dyn EventSink>,
        MessageContent::text("continue"),
        false,
        history,
    );
    turn.stage_build = stage_build;

    let result = crate::session::exec::executor::run_session_loop(
        make_session_context("root-history-own-region"),
        turn,
    )
    .await;

    assert!(!result.ok, "预取消 stage 应以 Interrupted 结束");
    let transcript = inspected_session.transcript();
    let transcript = transcript.read();
    assert_eq!(transcript.len(), 2);
    assert_eq!(
        transcript.ancestor_len(),
        0,
        "main-agent Phase 5 不得把已加载历史误标为 SubAgent ancestor"
    );
}

#[path = "executor_provenance_test.rs"]
mod provenance_tests;
