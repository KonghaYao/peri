//! Manual compact must preserve the SQLite commit outcome when either select drops its future.

use super::{make_bg_infra, make_intercept_request, MockEventSink};
use crate::session::exec::executor_helpers::InterceptOutcome;

use crate::thread::{ThreadId, ThreadMeta};
use async_trait::async_trait;
use peri_acp_types::command::command_handler::CommandHandler;
use peri_acp_types::command::command_route::RouteEntry;
use peri_acp_types::command::CommandContext;
use peri_acp_types::command::CommandOutcome;
use peri_acp_types::command::PromptStopReason;
use peri_acp_types::command::ResolvedCommand;
use peri_acp_types::event::EventSink;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::MessageContent;
use peri_acp_types::messages::MessageId;
use peri_acp_types::session_resources::{
    ActiveSessionSnapshot, BindingRecheck, BindingState, ChildResumeClaim, ChildSnapshot,
    ForkSnapshot, FrozenSnapshotBytes, NewSession, NewSessionMeta, PersistenceRecovery,
    RewindBoundary, RewindOutcome, SessionAvailability, SessionMetaPatch, SessionResourceError,
    SessionResourceErrorKind, SessionResourceResult, SessionResources, SessionSnapshot,
};
use peri_acp_types::store::{CompactionChange, PersistedPayload};
use peri_acp_types::workspace::{
    ResolvedWorkspace, ScopedThreadPage, ScopedThreadQuery, SessionBinding, SESSION_BINDING_VERSION,
};
use peri_resources::sessions::SessionResourcesImpl;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use tokio_util::sync::CancellationToken as AgentCancellationToken;

#[derive(Clone, Copy)]
enum CommitMode {
    Normal,
    CancelBefore,
    CancelAfter,
    ErrorAfter,
}
#[derive(Clone, Copy)]
enum HandlerPause {
    None,
    AfterPipeline,
    FailReload,
}

/// 真门面 + 提交点注入：除了 `apply_compaction` 与快照重载，其余行为逐项转发。
///
/// 转发而不是重实现：包装层只注入「提交点被取消 / 提交后确认丢失 / 重载失败」三种
/// 时序，存储语义仍由真实实现提供。
struct ControlledStore {
    inner: Arc<dyn SessionResources>,
    mode: CommitMode,
    cancel: AgentCancellationToken,
    fail_reload: AtomicBool,
    calls: AtomicUsize,
}

#[async_trait]
impl SessionResources for ControlledStore {
    async fn inspect_availability(
        &self,
        session: Option<&ThreadId>,
    ) -> SessionResourceResult<SessionAvailability> {
        self.inner.inspect_availability(session).await
    }

    async fn resolve_workspace(
        &self,
        cwd: &std::path::Path,
    ) -> SessionResourceResult<ResolvedWorkspace> {
        self.inner.resolve_workspace(cwd).await
    }

    async fn validate_session(
        &self,
        id: &ThreadId,
        workspace: &ResolvedWorkspace,
    ) -> SessionResourceResult<()> {
        self.inner.validate_session(id, workspace).await
    }

    async fn finish_close(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.inner.finish_close(id).await
    }

    async fn close_settlement(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<peri_acp_types::session_resources::CloseSettlement> {
        self.inner.close_settlement(id).await
    }

    async fn create_session(&self, input: &NewSession) -> SessionResourceResult<()> {
        self.inner.create_session(input).await
    }

    async fn abandon_initialization(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.inner.abandon_initialization(id).await
    }

    async fn begin_initialization(
        &self,
        draft: &peri_acp_types::session_resources::NewSessionDraft,
    ) -> SessionResourceResult<Arc<dyn peri_acp_types::session_resources::SessionInitialization>>
    {
        self.inner.begin_initialization(draft).await
    }

    async fn discard_incomplete_initialization(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.inner.discard_incomplete_initialization(id).await
    }

    async fn adopt_legacy_session(
        &self,
        id: &ThreadId,
        saved_cwd: &str,
        workspace: &ResolvedWorkspace,
        frozen: &FrozenSnapshotBytes,
    ) -> SessionResourceResult<()> {
        self.inner
            .adopt_legacy_session(id, saved_cwd, workspace, frozen)
            .await
    }

    async fn load_session_snapshot(&self, id: &ThreadId) -> SessionResourceResult<SessionSnapshot> {
        if self.fail_reload.load(Ordering::SeqCst) {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Unavailable {
                    detail: "injected canonical reload failure".to_owned(),
                },
            ));
        }
        self.inner.load_session_snapshot(id).await
    }

    async fn load_session_binding(&self, id: &ThreadId) -> SessionResourceResult<BindingState> {
        self.inner.load_session_binding(id).await
    }

    async fn validate_bound_workspace(
        &self,
        id: &ThreadId,
        check: BindingRecheck,
    ) -> SessionResourceResult<ResolvedWorkspace> {
        self.inner.validate_bound_workspace(id, check).await
    }

    async fn load_session_history(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<Vec<PersistedPayload>> {
        self.inner.load_session_history(id).await
    }

    async fn load_session_meta(&self, id: &ThreadId) -> SessionResourceResult<ThreadMeta> {
        self.inner.load_session_meta(id).await
    }

    async fn list_sessions(
        &self,
        query: &ScopedThreadQuery,
    ) -> SessionResourceResult<ScopedThreadPage> {
        self.inner.list_sessions(query).await
    }

    async fn list_children(&self, parent: &ThreadId) -> SessionResourceResult<Vec<ThreadMeta>> {
        self.inner.list_children(parent).await
    }

    async fn list_session_tree(&self, root: &ThreadId) -> SessionResourceResult<Vec<ThreadMeta>> {
        self.inner.list_session_tree(root).await
    }

    async fn append_history(
        &self,
        id: &ThreadId,
        payloads: &[PersistedPayload],
    ) -> SessionResourceResult<()> {
        self.inner.append_history(id, payloads).await
    }

    async fn append_reminder_if_absent(
        &self,
        id: &ThreadId,
        message_id: peri_acp_types::messages::MessageId,
        reminder: &peri_acp_types::system_reminder::TrustedSystemReminder,
    ) -> SessionResourceResult<bool> {
        self.inner
            .append_reminder_if_absent(id, message_id, reminder)
            .await
    }

    async fn mark_session_closing(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.inner.mark_session_closing(id).await
    }

    async fn is_session_closing(&self, id: &ThreadId) -> SessionResourceResult<bool> {
        self.inner.is_session_closing(id).await
    }

    async fn save_fork(&self, fork: &ForkSnapshot) -> SessionResourceResult<()> {
        self.inner.save_fork(fork).await
    }

    async fn save_child(&self, child: &ChildSnapshot) -> SessionResourceResult<()> {
        self.inner.save_child(child).await
    }

    async fn claim_child_resume(
        &self,
        child: &ThreadId,
        root: &ThreadId,
    ) -> SessionResourceResult<Box<dyn ChildResumeClaim>> {
        self.inner.claim_child_resume(child, root).await
    }

    async fn apply_compaction(
        &self,
        id: &ThreadId,
        change: &CompactionChange,
    ) -> SessionResourceResult<()> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if matches!(self.mode, CommitMode::CancelBefore) {
            self.cancel.cancel();
            return std::future::pending().await;
        }
        let result = self.inner.apply_compaction(id, change).await;
        match self.mode {
            CommitMode::CancelAfter => {
                self.cancel.cancel();
                std::future::pending().await
            }
            CommitMode::ErrorAfter => Err(SessionResourceError::persistence_uncertain(Some(
                id.clone(),
            ))),
            _ => result,
        }
    }

    async fn apply_message_projections(
        &self,
        id: &ThreadId,
        updates: &[(MessageId, peri_acp_types::store::MessageFlags)],
    ) -> SessionResourceResult<()> {
        self.inner.apply_message_projections(id, updates).await
    }

    async fn rewind_history(
        &self,
        id: &ThreadId,
        boundary: RewindBoundary,
        clear_excluded: &[MessageId],
    ) -> SessionResourceResult<RewindOutcome> {
        self.inner
            .rewind_history(id, boundary, clear_excluded)
            .await
    }

    async fn remove_history_entries(
        &self,
        id: &ThreadId,
        ids: &[MessageId],
    ) -> SessionResourceResult<()> {
        self.inner.remove_history_entries(id, ids).await
    }

    async fn update_session_meta(
        &self,
        id: &ThreadId,
        patch: &SessionMetaPatch,
    ) -> SessionResourceResult<()> {
        self.inner.update_session_meta(id, patch).await
    }

    async fn delete_session_tree(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.inner.delete_session_tree(id).await
    }

    async fn recover_session_persistence(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<PersistenceRecovery> {
        self.inner.recover_session_persistence(id).await
    }

    async fn drain_persistence(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.inner.drain_persistence(id).await
    }
}

struct SummaryModel;
#[async_trait]
impl peri_model::Model for SummaryModel {
    fn capabilities(&self) -> peri_model::ModelCapabilities {
        Default::default()
    }
    async fn stream(
        &self,
        _: peri_model::ModelRequest,
        _: AgentCancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelStream> {
        Err(peri_model::ModelError::cancelled())
    }
    async fn complete(
        &self,
        _: peri_model::ModelRequest,
        _: AgentCancellationToken,
    ) -> peri_model::ModelResult<peri_model::ModelResponse> {
        peri_model::ModelResponse::try_new(
            peri_model::ModelMessage::assistant_text("<summary>manual committed summary</summary>"),
            peri_model::StopReason::EndTurn,
            None,
            None,
        )
    }
}

struct PipelineHandler {
    pause: HandlerPause,
    store: Arc<ControlledStore>,
}
#[async_trait]
impl CommandHandler for PipelineHandler {
    async fn execute(&self, ctx: CommandContext) -> CommandOutcome {
        let cancel = ctx.cancel_token.clone();
        let result = crate::session::exec::compact_pipeline::execute_compact(ctx).await;
        if !matches!(self.pause, HandlerPause::None) {
            self.store.fail_reload.store(
                matches!(self.pause, HandlerPause::FailReload),
                Ordering::SeqCst,
            );
            cancel.cancel();
            return std::future::pending().await;
        }
        CommandOutcome::Done(result)
    }
}

struct Case {
    _dir: tempfile::TempDir,
    _repo: tempfile::TempDir,
    /// 初始化会话资源，供 compact 的持久化与取消路径使用。
    store: Arc<ControlledStore>,
    thread_id: ThreadId,
    history: Vec<BaseMessage>,
    report_id: MessageId,
    result: peri_acp_types::session::PromptResult,
    done_count: usize,
    done_reasons: Vec<String>,
    refresh_calls: Arc<AtomicUsize>,
    order: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

/// 记录 CompactCompleted 与刷新钩子的相对顺序，其余转发给既有 MockEventSink。
struct RecordingSink {
    inner: Arc<MockEventSink>,
    order: Arc<std::sync::Mutex<Vec<&'static str>>>,
}

#[async_trait]
impl EventSink for RecordingSink {
    async fn push_event(
        &self,
        session_id: &str,
        event: &peri_acp_types::event::ExecutorEvent,
        context_window: u32,
    ) -> Result<(), peri_acp_types::event::EventSinkError> {
        if matches!(
            event,
            peri_acp_types::event::ExecutorEvent::CompactCompleted { .. }
        ) {
            self.order
                .lock()
                .expect("order mutex must remain unpoisoned")
                .push("compact_completed");
        }
        self.inner
            .push_event(session_id, event, context_window)
            .await
    }

    async fn push_done(&self, session_id: &str, stop_reason: &str, request_id: Option<&str>) {
        self.inner
            .push_done(session_id, stop_reason, request_id)
            .await;
    }
}

async fn run_case(mode: CommitMode, pause: HandlerPause, pre_cancel: bool) -> Case {
    let dir = tempfile::tempdir().expect("the temporary test directory must be available");
    let repo = crate::session::test_resources::git_repository();
    let cancel = AgentCancellationToken::new();
    let inner: Arc<dyn SessionResources> = Arc::new(
        SessionResourcesImpl::open(dir.path().join("manual.db"))
            .await
            .expect("the temporary session store fixture must open successfully"),
    );
    let store = Arc::new(ControlledStore {
        inner: Arc::clone(&inner),
        mode,
        cancel: cancel.clone(),
        fail_reload: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
    });
    // 真门面建会话：绑定 + frozen + 执行代际一次落盘，写入门禁才有 owner。
    let workspace = inner
        .resolve_workspace(repo.path())
        .await
        .expect("the resolve workspace fixture result is required for this assertion");
    let thread_id = uuid::Uuid::now_v7().to_string();
    let session = NewSession {
        thread_id: thread_id.clone(),
        created_at: chrono::Utc::now().to_rfc3339(),
        meta: NewSessionMeta {
            title: Some("manual compact".to_owned()),
            cwd: workspace.cwd.to_string_lossy().into_owned(),
            parent_thread_id: None,
            hidden: false,
            cancel_policy: Default::default(),
            snapshot_at_message_id: None,
        },
        binding: SessionBinding {
            schema_version: SESSION_BINDING_VERSION,
            revision: 1,
            project_id: workspace.project_id,
            workspace_id: workspace.workspace_id,
            cwd_relative_to_workspace: workspace.relative_cwd.clone(),
        },
        frozen: FrozenSnapshotBytes::new("{\"version\":1,\"manual\":true}"),
    };
    inner
        .create_session(&session)
        .await
        .expect("the create session fixture result is required for this assertion");
    let history = vec![
        BaseMessage::human("old manual question"),
        BaseMessage::ai("old manual answer"),
    ];
    use peri_acp_types::system_reminder::{
        ReminderAudience, ReminderAudiences, ReminderCategory, ReminderDelivery, ReminderSeverity,
        ReminderSource, SystemReminder, TrustedSystemReminderFactory, SYSTEM_REMINDER_VERSION,
    };
    let report_id = MessageId::new();
    let mut payloads: Vec<_> = history
        .iter()
        .cloned()
        .map(PersistedPayload::Message)
        .collect();
    payloads.push(PersistedPayload::SystemReminder {
        id: report_id,
        reminder: TrustedSystemReminderFactory::for_producer()
            .construct(SystemReminder {
                version: SYSTEM_REMINDER_VERSION,
                category: ReminderCategory::Task,
                source: ReminderSource("subagent".into()),
                kind: "completed".into(),
                severity: ReminderSeverity::Info,
                delivery: ReminderDelivery::Configurable,
                audiences: ReminderAudiences(vec![ReminderAudience::Model]),
                body: "MANUAL_REPORT_MUST_SURVIVE_CANCEL".to_owned(),
                summary: None,
                metadata: serde_json::json!({}),
            })
            .expect("the construct fixture result is required for this assertion"),
    });
    inner
        .append_history(&thread_id, &payloads)
        .await
        .expect("the append history fixture result is required for this assertion");
    if pre_cancel {
        cancel.cancel();
    }
    let handler: Arc<dyn CommandHandler> = Arc::new(PipelineHandler {
        pause,
        store: store.clone(),
    });
    let lookup: crate::session::exec::executor_helpers::intercept::CommandLookupFn =
        Arc::new(move |_| {
            let mut entry = crate::session::exec::executor_helpers::tests::test_route_entry();
            entry.handler = handler.clone();
            Some(ResolvedCommand {
                entry: Arc::new(entry),
                args: String::new(),
            })
        });
    let content = MessageContent::text("/compact");
    let order = Arc::new(std::sync::Mutex::new(Vec::new()));
    let inner_sink = Arc::new(MockEventSink::new());
    let sink = Arc::new(RecordingSink {
        inner: Arc::clone(&inner_sink),
        order: Arc::clone(&order),
    });
    let event_sink: Arc<dyn EventSink> = sink.clone();
    let (bg_tx, task_manager) = crate::session::exec::executor_helpers::tests::make_bg_infra();
    let model: Option<Arc<dyn peri_model::Model>> = Some(Arc::new(SummaryModel));
    let mut req = crate::session::exec::executor_helpers::tests::make_intercept_request(
        &content,
        &history,
        "manual",
        &cancel,
        &event_sink,
        &bg_tx,
        &task_manager,
        lookup,
    );
    req.history_payloads = std::borrow::Cow::Owned(payloads);
    req.cwd = workspace
        .cwd
        .to_str()
        .expect("the fixture text must be valid UTF-8");
    req.session_resources = Some(store.clone());
    req.thread_id = Some(thread_id.clone());
    req.auxiliary_model = &model;
    let refresh_calls = Arc::new(AtomicUsize::new(0));
    {
        let calls = Arc::clone(&refresh_calls);
        let order = Arc::clone(&order);
        let snapshot = crate::session::exec::executor::FrozenSessionData::from_frozen_parts(
            crate::session::FrozenContext::builder()
                .system_prompt("REFRESHED_SYSTEM")
                .build(),
            None,
        );
        req.frozen_refresh = Some(crate::session::exec::executor::FrozenRefresh(Arc::new(
            move || {
                let calls = Arc::clone(&calls);
                let order = Arc::clone(&order);
                let snapshot = snapshot.clone();
                Box::pin(async move {
                    order
                        .lock()
                        .expect("order mutex must remain unpoisoned")
                        .push("refresh");
                    calls.fetch_add(1, Ordering::SeqCst);
                    Ok(snapshot)
                })
            },
        )));
    }
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::session::exec::executor_helpers::intercept_immediate_command(req),
    )
    .await
    .expect("manual cancellation must terminate");
    let InterceptOutcome::Handled(result) = outcome else {
        panic!("manual command must be handled");
    };
    let done_reasons = inner_sink
        .push_done_stop_reasons
        .lock()
        .expect("sink push done stop reasons mutex must remain unpoisoned throughout the test")
        .clone();
    Case {
        _dir: dir,
        _repo: repo,
        store,
        thread_id,
        history,
        report_id,
        result: *result,
        done_count: inner_sink.push_done_count(),
        done_reasons,
        refresh_calls,
        order,
    }
}

/// 磁盘事实（payload/flags 同一次一致快照读取）。
///
/// 直读**未被注入**的真实门面：包装层注入的是「调用方看到的读失败」，验证落库事实时
/// 不能连它一起读，否则断言会被注入本身带偏。
async fn stored_snapshot(case: &Case) -> SessionSnapshot {
    case.store
        .inner
        .load_session_snapshot(&case.thread_id)
        .await
        .expect("the load session snapshot fixture result is required for this assertion")
}

/// 磁盘上的**有效**视图（未排除 own 条目）：与 `stored_snapshot` 同一真实门面，
/// 差别只在范围。用于核对「重载出来的热态快照」——它就该等于这份有效集合。
async fn active_snapshot(case: &Case) -> ActiveSessionSnapshot {
    case.store
        .inner
        .load_active_snapshot(&case.thread_id)
        .await
        .expect("the load active snapshot fixture result is required for this assertion")
}

async fn assert_durable_summary(case: &Case) {
    let payloads = stored_snapshot(case).await.payloads;
    assert!(payloads.iter().any(|payload| payload
        .as_message()
        .is_some_and(|message| message.content().contains("manual committed summary"))));
    assert!(payloads
        .iter()
        .any(|payload| payload.id() == case.report_id));
    let flags = stored_snapshot(case).await.flags;
    assert!(
        flags[&case.report_id].excluded,
        "已确认或磁盘已提交的 Full 必须一并排除旧报告"
    );
    assert!(case
        .history
        .iter()
        .all(|message| flags[&message.id()].excluded));
    assert_eq!(case.done_count, 1);
}

#[tokio::test]
async fn test_manual_compact_cancel_before_commit_requires_reload_without_deleting_history() {
    let case = run_case(CommitMode::CancelBefore, HandlerPause::None, false).await;
    assert!(case.result.persistence_inconsistent);
    assert!(!case.result.ok);
    assert!(case.result.failure.is_some());
    assert_eq!(
        stored_snapshot(&case)
            .await
            .payloads
            .iter()
            .filter(|payload| payload.as_message().is_some())
            .count(),
        2
    );
    assert!(stored_snapshot(&case).await.flags.is_empty());
    assert!(stored_snapshot(&case)
        .await
        .payloads
        .iter()
        .any(|p| p.id() == case.report_id));
    assert_eq!(case.done_count, 1);
    assert_eq!(case.refresh_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_manual_compact_cancel_after_sql_commit_requires_reload_and_keeps_summary() {
    let case = run_case(CommitMode::CancelAfter, HandlerPause::None, false).await;
    assert!(case.result.persistence_inconsistent);
    assert!(!case.result.ok);
    assert!(case.result.failure.is_some());
    assert_eq!(case.result.stop_reason, PromptStopReason::EndTurn);
    assert_eq!(
        case.done_reasons,
        ["end_turn"],
        "未确认提交必须保留 Internal/reload 终态"
    );
    assert_durable_summary(&case).await;
    assert_eq!(case.refresh_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_manual_compact_error_after_sql_commit_requires_reload_and_keeps_summary() {
    let case = run_case(CommitMode::ErrorAfter, HandlerPause::None, false).await;
    assert!(case.result.persistence_inconsistent);
    assert!(case.result.failure.is_some());
    assert_durable_summary(&case).await;
    assert_eq!(case.refresh_calls.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn test_manual_compact_cancel_after_confirmed_pipeline_restores_canonical_payloads() {
    let case = run_case(CommitMode::Normal, HandlerPause::AfterPipeline, false).await;
    assert!(!case.result.persistence_inconsistent);
    assert!(case.result.history_replaced_by_compaction);
    assert!(case.result.failure.is_none());
    assert_eq!(case.result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(case.done_reasons, ["cancelled"]);
    assert_eq!(case.result.messages.len(), 1);
    assert!(case.result.messages[0]
        .content()
        .contains("manual committed summary"));
    // 重载产物是「有效集合」：与磁盘上的有效视图逐 id 对齐（被排除原文仍在存储里，
    // 但既不进热态快照，也不作为重载结果返回）。
    let stored = active_snapshot(&case).await.payloads;
    assert_eq!(
        case.result
            .persisted_payloads
            .iter()
            .map(PersistedPayload::id)
            .collect::<Vec<_>>(),
        stored.iter().map(PersistedPayload::id).collect::<Vec<_>>()
    );
    assert_durable_summary(&case).await;
    assert_eq!(
        case.refresh_calls.load(Ordering::SeqCst),
        1,
        "已确认的 Full 刷新在 pipeline 与恢复分支之间只执行一次"
    );
}

#[tokio::test]
async fn test_manual_compact_confirmed_full_refreshes_once() {
    let case = run_case(CommitMode::Normal, HandlerPause::None, false).await;
    assert!(!case.result.persistence_inconsistent);
    assert!(case.result.history_replaced_by_compaction);
    assert!(case.result.failure.is_none());
    assert_eq!(case.result.stop_reason, PromptStopReason::EndTurn);
    assert_durable_summary(&case).await;
    assert_eq!(
        case.refresh_calls.load(Ordering::SeqCst),
        1,
        "手动 Full 提交后、完成反馈前等待一次有界刷新"
    );
}

/// [回归测试] 手动 Full 的刷新先于 `CompactCompleted` 事件发送。
#[tokio::test]
async fn test_manual_compact_refreshes_before_compact_completed_event() {
    let case = run_case(CommitMode::Normal, HandlerPause::None, false).await;
    assert_eq!(
        *case
            .order
            .lock()
            .expect("order mutex must remain unpoisoned"),
        vec!["refresh", "compact_completed"]
    );
}

#[tokio::test]
async fn test_manual_compact_confirmed_commit_reload_error_fails_closed() {
    let case = run_case(CommitMode::Normal, HandlerPause::FailReload, false).await;
    assert!(case.result.persistence_inconsistent);
    assert!(!case.result.history_replaced_by_compaction);
    assert!(case.result.failure.is_some());
    assert_durable_summary(&case).await;
    assert_eq!(case.refresh_calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn test_manual_compact_precancel_preserves_verified_history_without_store_commit() {
    let case = run_case(CommitMode::Normal, HandlerPause::None, true).await;
    assert!(!case.result.persistence_inconsistent);
    assert!(!case.result.history_replaced_by_compaction);
    assert!(case.result.failure.is_none());
    assert_eq!(case.result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(case.done_reasons, ["cancelled"]);
    assert_eq!(case.store.calls.load(Ordering::SeqCst), 0);
    assert!(stored_snapshot(&case).await.flags.is_empty());
    assert!(case
        .result
        .persisted_payloads
        .iter()
        .any(|p| p.id() == case.report_id));
    assert_eq!(case.result.messages.len(), 2);
    assert_eq!(case.done_count, 1);
    assert_eq!(case.refresh_calls.load(Ordering::SeqCst), 0);
}

/// 新增：cancel 分支（外层 cancel 已触发）→ Handled(Cancelled) + push_done，
/// messages = history 原样（cancel 语义保持）。
#[tokio::test]
async fn test_intercept_cancel_outcome_returns_handled_cancelled() {
    // Arrange：预先 cancel；handler 挂一个永不返回的假 handler 保证 select
    // 必然走 cancel 分支（与 PendingEventSink 同理——瞬时命令可能先完成）。
    struct PendingHandler;
    #[async_trait]
    impl CommandHandler for PendingHandler {
        async fn execute(&self, _ctx: CommandContext) -> CommandOutcome {
            std::future::pending::<()>().await;
            unreachable!("pending 永不返回");
        }
    }
    let lookup: crate::session::exec::executor_helpers::intercept::CommandLookupFn =
        Arc::new(|text: &str| {
            if text == "pending" {
                Some(ResolvedCommand {
                    entry: Arc::new(RouteEntry {
                        fullname: "core:pending".to_string(),
                        aliases: vec![],
                        description: "pending handler".to_string(),
                        kind: peri_acp_types::command::command_route::CommandEntryKind::Command,
                        category: None,
                        args_schema: None,
                        handler: Arc::new(PendingHandler),
                        provenance: peri_acp_types::command::command_route::CommandProvenance {
                            source: peri_acp_types::command::command_route::CommandSource::Core,
                            lifecycle:
                                peri_acp_types::command::command_route::CommandLifecycle::Connected,
                        },
                    }),
                    args: String::new(),
                })
            } else {
                None
            }
        });

    let content = MessageContent::text("/pending");
    let history: Vec<BaseMessage> = vec![BaseMessage::human("hello")];
    let cancel = AgentCancellationToken::new();
    cancel.cancel();
    let mock_sink = Arc::new(MockEventSink::new());
    let sink: Arc<dyn EventSink> = Arc::clone(&mock_sink) as Arc<dyn EventSink>;
    let (bg_tx, bg_reg) = make_bg_infra();
    let req = make_intercept_request(
        &content,
        &history,
        "test-session",
        &cancel,
        &sink,
        &bg_tx,
        &bg_reg,
        lookup,
    );

    // Act
    let result = crate::session::exec::executor_helpers::intercept_immediate_command(req).await;

    // Assert：cancel 分支 → Handled(Cancelled) + history 原样 + push_done
    let InterceptOutcome::Handled(prompt_result) = result else {
        panic!("cancel 分支应返回 Handled");
    };
    assert_eq!(prompt_result.stop_reason, PromptStopReason::Cancelled);
    assert_eq!(prompt_result.messages.len(), 1, "cancel 应返回原样 history");
    assert!(prompt_result.ok);
    assert_eq!(
        mock_sink.push_done_count(),
        1,
        "cancel 分支必须调用 push_done（TRAP 守护）"
    );
}
