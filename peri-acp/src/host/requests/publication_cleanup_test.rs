//! 发布失败清理不得覆盖原始错误（P1）。
//!
//! 用人为注入的通用失败验证：`session/new` / `session/fork` / 共享 fork 在 P5 提交 frozen
//! 之后的 consumer 挂载阶段失败时，清理阶段的 `abandon` / `shutdown` / 补偿失败都不得覆盖
//! 真实的启动错误，已提交 frozen 的草稿也不得被撤销；fork 的并发 live 分支同理。
#![cfg(unix)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use std::time::Duration;

use async_trait::async_trait;
use peri_acp_types::history_page::{
    HistoryCursor, HistoryForwardCursor, HistoryPage, HistoryPageBounds, HistorySegment,
};
use peri_acp_types::history_window::{
    HistoryBodyChunk, HistoryCommittedTail, HistoryReadTicket, HistorySource,
};
use peri_acp_types::messages::MessageId;
use peri_acp_types::session::{
    MqCancelOutcome, MqEnqueueOutcome, MqEntry, MqFilter, MqInput, MqReceiveOutcome,
    MqReceiveSelection,
};
use peri_acp_types::session_resources::{
    ActiveSessionSnapshot, BindingRecheck, BindingState, ChildResumeClaim, ChildSnapshot,
    CloseSettlement, ForkSnapshot, FrozenSnapshotBytes, FrozenState, NewSession, NewSessionDraft,
    PersistenceRecovery, RewindBoundary, RewindCandidate, RewindOutcome, SessionAvailability,
    SessionHistoryWindowBounds, SessionInitialization, SessionMetaPatch, SessionResourceError,
    SessionResourceErrorKind, SessionResourceResult, SessionResources, SessionSnapshot,
    TerminalSettlementOutcome,
};
use peri_acp_types::store::{CompactionChange, MessageFlags, PersistedPayload};
use peri_acp_types::system_reminder::TrustedSystemReminder;
use peri_acp_types::thread::{AgentStatus, ThreadId, ThreadMeta, WorkState};
use peri_acp_types::workspace::{ResolvedWorkspace, ScopedThreadPage, ScopedThreadQuery};
use serde_json::json;
use serial_test::serial;

use crate::host::requests::tests::{HomeDirGuard, MockTransport};
use crate::host::workspace::board_consumer_test_hook::with_board_startup;
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::provider::LlmProvider;
use crate::transport::AcpTransport;

type Transport = Arc<dyn AcpTransport>;
type SharedSessionStates = Mutex<Option<Weak<tokio::sync::Mutex<HashMap<String, SessionState>>>>>;

/// 人为注入的通用 Board consumer 启动失败（test-only seam）。
///
/// 测试桩激活时 `start_board_consumer` 直接返回该错误，由 `start_consumers`
/// 包装为 -32603；不依赖真实 vb、Board 私有目录校验或租约语义，只用来制造
/// 可断言的原始启动失败。
const INJECTED_CONSUMER_FAILURE: &str = "injected: Board consumer startup failed";

fn hermetic_home(tmp: &tempfile::TempDir) -> HomeDirGuard {
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    HomeDirGuard::set(&home)
}

fn write_settings(target: &Path) {
    std::fs::create_dir_all(target.join(".peri")).unwrap();
    std::fs::write(
        target.join(".peri/settings.json"),
        r#"{"config":{"active_alias":"sonnet","providers":[{"id":"test","type":"openai","apiKey":"key","models":{"sonnet":"model"}}],"betas":{"coordinator-v1":true}}}"#,
    )
    .unwrap();
}

fn write_hanging_session_end_hook(target: &Path) {
    let claude = target.join(".claude");
    std::fs::create_dir_all(&claude).unwrap();
    // 记录真正进入 SessionEnd 的会话。使用 hook 的工作目录，避免将临时路径拼进 shell。
    let command = "cat > session-end.json && while [ ! -f release ]; do sleep 0.02; done && touch session-end-finished";
    let settings = json!({
        "hooks": {
            "SessionEnd": [{
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "async": true,
                    "timeout": 30
                }]
            }]
        }
    });
    std::fs::write(claude.join("settings.json"), settings.to_string()).unwrap();
}

fn create_target(tmp: &tempfile::TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let startup = tmp.path().join("startup");
    let target = tmp.path().join("target");
    std::fs::create_dir(&startup).unwrap();
    std::fs::create_dir(&target).unwrap();
    let startup = startup.canonicalize().unwrap();
    let target = target.canonicalize().unwrap();
    write_settings(&target);
    (startup, target)
}

/// 使用真实 SQLite 门面，记录初始化与 fork 的撤销，在需要时注入补偿失败或并发发布。
struct PublicationFaults {
    target_id: Mutex<Option<ThreadId>>,
    abandoned: Mutex<Vec<ThreadId>>,
    fail_abandon: AtomicBool,
    inject_live_target: AtomicBool,
    live_generation: OnceLock<u64>,
    shared: SharedSessionStates,
}

impl PublicationFaults {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            target_id: Mutex::new(None),
            abandoned: Mutex::new(Vec::new()),
            fail_abandon: AtomicBool::new(false),
            inject_live_target: AtomicBool::new(false),
            live_generation: OnceLock::new(),
            shared: Mutex::new(None),
        })
    }

    fn target_id(&self) -> String {
        self.target_id
            .lock()
            .unwrap()
            .clone()
            .expect("save_fork must record the fork target id")
    }

    fn abandoned(&self) -> Vec<ThreadId> {
        self.abandoned.lock().unwrap().clone()
    }
}

struct FaultResources {
    inner: Arc<dyn SessionResources>,
    faults: Arc<PublicationFaults>,
}

// 提交后误调 abandon 也会因 Conflict 而留下原稿。直接记录调用，避免快照断言漏报。
struct ObservedInitialization {
    inner: Arc<dyn SessionInitialization>,
    faults: Arc<PublicationFaults>,
}

#[async_trait]
impl SessionInitialization for ObservedInitialization {
    fn thread_id(&self) -> &ThreadId {
        self.inner.thread_id()
    }

    async fn commit_frozen(&self, frozen: &FrozenSnapshotBytes) -> SessionResourceResult<()> {
        self.inner.commit_frozen(frozen).await
    }

    async fn abandon(self: Arc<Self>) -> SessionResourceResult<()> {
        self.faults
            .abandoned
            .lock()
            .unwrap()
            .push(self.thread_id().clone());
        self.inner.clone().abandon().await
    }
}

macro_rules! forward_session_resources {
    ($( $method:ident ( $( $argument:ident : $kind:ty ),* ) -> $output:ty; )*) => {
        #[async_trait]
        impl SessionResources for FaultResources {
            fn oauth_credentials(
                &self,
            ) -> Option<Arc<dyn peri_acp_types::oauth_credentials::OAuthCredentialPort>> {
                self.inner.oauth_credentials()
            }

            fn oauth_credentials_for_workspace(
                &self,
                workspace_id: peri_acp_types::workspace::WorkspaceId,
            ) -> Option<Arc<dyn peri_acp_types::oauth_credentials::OAuthCredentialPort>> {
                self.inner.oauth_credentials_for_workspace(workspace_id)
            }

            fn supports_history_window(&self) -> bool {
                self.inner.supports_history_window()
            }

            fn install_receive_gate(&self, gate: peri_acp_types::session::ReceiveGate) {
                self.inner.install_receive_gate(gate)
            }

            $(async fn $method(&self, $( $argument: $kind ),*) -> SessionResourceResult<$output> {
                self.inner.$method($( $argument ),*).await
            })*

            async fn begin_initialization(
                &self,
                draft: &NewSessionDraft,
            ) -> SessionResourceResult<Arc<dyn SessionInitialization>> {
                Ok(Arc::new(ObservedInitialization {
                    inner: self.inner.begin_initialization(draft).await?,
                    faults: self.faults.clone(),
                }))
            }

            async fn abandon_initialization(&self, id: &ThreadId) -> SessionResourceResult<()> {
                self.faults.abandoned.lock().unwrap().push(id.clone());
                if self.faults.fail_abandon.load(Ordering::Acquire) {
                    return Err(SessionResourceError::new(
                        SessionResourceErrorKind::Unavailable {
                            detail: "injected: abandon failed".to_owned(),
                        },
                    ));
                }
                self.inner.abandon_initialization(id).await
            }

            async fn save_fork(&self, fork: &ForkSnapshot) -> SessionResourceResult<()> {
                self.inner.save_fork(fork).await?;
                self.faults
                    .target_id
                    .lock()
                    .unwrap()
                    .replace(fork.target.thread_id.clone());
                if self.faults.inject_live_target.load(Ordering::Acquire) {
                    let sessions = self.faults.shared.lock().unwrap().as_ref()
                        .and_then(Weak::upgrade).expect("shared sessions must be live");
                    let mut states = sessions.try_lock().expect("fork must not hold the live map while saving");
                    let live = SessionState::view_only(
                        fork.target.thread_id.clone(),
                        fork.target.thread_id.clone(),
                        fork.target.meta.cwd.clone(),
                    );
                    self.faults.live_generation.set(live.session_generation).unwrap();
                    assert!(states.insert(fork.target.thread_id.clone(), live).is_none());
                }
                Ok(())
            }
        }
    };
}

forward_session_resources! {
    inspect_availability(session: Option<&ThreadId>) -> SessionAvailability;
    resolve_workspace(cwd: &std::path::Path) -> ResolvedWorkspace;
    validate_session(id: &ThreadId, workspace: &ResolvedWorkspace) -> ();
    finish_close(id: &ThreadId) -> ();
    close_settlement(id: &ThreadId) -> CloseSettlement;
    create_session(input: &NewSession) -> ();
    discard_incomplete_initialization(id: &ThreadId) -> ();
    adopt_legacy_session(id: &ThreadId, saved_cwd: &str, workspace: &ResolvedWorkspace, frozen: &FrozenSnapshotBytes) -> ();
    relink_unbound_session(id: &ThreadId) -> ResolvedWorkspace;
    load_session_snapshot(id: &ThreadId) -> SessionSnapshot;
    load_fork_snapshot(id: &ThreadId) -> SessionSnapshot;
    load_active_snapshot(id: &ThreadId) -> ActiveSessionSnapshot;
    load_frozen_state(id: &ThreadId) -> FrozenState;
    load_session_binding(id: &ThreadId) -> BindingState;
    validate_bound_workspace(id: &ThreadId, check: BindingRecheck) -> ResolvedWorkspace;
    load_session_meta(id: &ThreadId) -> ThreadMeta;
    load_session_history(id: &ThreadId) -> Vec<PersistedPayload>;
    load_rewind_candidates(id: &ThreadId, limit: usize) -> Vec<RewindCandidate>;
    load_history_page(id: &ThreadId, cursor: Option<&HistoryCursor>, limit: usize, byte_budget: usize) -> HistoryPage;
    load_history_segment(id: &ThreadId, cursor: Option<&HistoryForwardCursor>, limit: usize, byte_budget: usize) -> HistorySegment;
    history_page_bounds(id: &ThreadId) -> HistoryPageBounds;
    history_window_bounds(id: &ThreadId) -> SessionHistoryWindowBounds;
    load_history_window_page(id: &ThreadId, plan: &peri_acp_types::session_resources::HistoryWindowPagePlan) -> peri_acp_types::session_resources::HistoryWindowRows;
    seek_history_window(id: &ThreadId, source: HistorySource, anchor: MessageId, before_limit: usize, after_limit: usize, byte_budget: usize, committed_tail: &HistoryCommittedTail) -> peri_acp_types::session_resources::HistoryWindowRows;
    load_history_body_chunk(id: &ThreadId, source: HistorySource, entry_id: MessageId, offset: u64, max_bytes: u32, committed_tail: Option<&HistoryCommittedTail>, read_ticket: &HistoryReadTicket) -> HistoryBodyChunk;
    load_entry_positions(id: &ThreadId) -> HashMap<MessageId, u64>;
    inherited_archive_root(id: &ThreadId, source: &ThreadId, anchor: MessageId) -> peri_acp_types::context_archive::ArchiveRoot;
    read_archive_metadata(id: &ThreadId, query: &peri_acp_types::context_archive::ArchiveMetadataQuery) -> peri_acp_types::context_archive::ArchiveMetadataPage;
    read_archive_chunk(id: &ThreadId, query: &peri_acp_types::context_archive::ArchiveChunkQuery) -> peri_acp_types::context_archive::ArchiveChunk;
    read_archive_chunks(id: &ThreadId, batch: &peri_acp_types::context_archive::ArchiveChunkBatch) -> Vec<peri_acp_types::context_archive::ArchiveChunk>;
    load_message_flags(id: &ThreadId, ids: &[MessageId]) -> HashMap<MessageId, MessageFlags>;
    load_recovery_scope(id: &ThreadId) -> peri_acp_types::recovery::RecoveryScope;
    load_interrupted_threads(id: &ThreadId) -> Vec<peri_acp_types::recovery::InterruptedThread>;
    session_environment_id(id: &ThreadId) -> Option<String>;
    session_workspace_id(id: &ThreadId) -> Option<peri_acp_types::workspace::WorkspaceId>;
    list_machines() -> Vec<peri_acp_types::workspace::MachineInfo>;
    list_workspaces(machine_id: &str) -> Vec<peri_acp_types::workspace::WorkspaceInfo>;
    rename_machine(machine_id: &str, name: &str) -> ();
    list_sessions(query: &ScopedThreadQuery) -> ScopedThreadPage;
    list_archived_sessions(query: &ScopedThreadQuery) -> ScopedThreadPage;
    set_session_archived(id: &ThreadId, archived: bool) -> ();
    list_children(parent: &ThreadId) -> Vec<ThreadMeta>;
    list_session_tree(root: &ThreadId) -> Vec<ThreadMeta>;
    append_history(id: &ThreadId, payloads: &[PersistedPayload]) -> ();
    append_reminder_if_absent(id: &ThreadId, message_id: MessageId, reminder: &TrustedSystemReminder) -> bool;
    mark_session_closing(id: &ThreadId) -> ();
    is_session_closing(id: &ThreadId) -> bool;
    save_child(child: &ChildSnapshot) -> ();
    claim_child_resume(child: &ThreadId, root: &ThreadId) -> Box<dyn ChildResumeClaim>;
    apply_compaction(id: &ThreadId, change: &CompactionChange) -> ();
    apply_message_projections(id: &ThreadId, updates: &[(MessageId, MessageFlags)]) -> ();
    rewind_history(id: &ThreadId, boundary: RewindBoundary, clear_excluded: &[MessageId]) -> RewindOutcome;
    remove_history_entries(id: &ThreadId, ids: &[MessageId]) -> ();
    update_session_meta(id: &ThreadId, patch: &SessionMetaPatch) -> ();
    set_work_state(id: &ThreadId, state: WorkState) -> ();
    settle_work_state_after_turn(id: &ThreadId) -> bool;
    set_context_usage(id: &ThreadId, tokens: Option<u64>) -> ();
    delete_session_tree(id: &ThreadId) -> ();
    recover_session_persistence(id: &ThreadId) -> PersistenceRecovery;
    drain_persistence(id: &ThreadId) -> ();
    mq_enqueue(thread_id: &ThreadId, input: MqInput) -> MqEnqueueOutcome;
    mq_query(thread_id: &ThreadId, filter: MqFilter) -> Vec<MqEntry>;
    mq_cancel(thread_id: &ThreadId, id: MessageId) -> MqCancelOutcome;
    mq_receive(thread_id: &ThreadId, selection: MqReceiveSelection) -> MqReceiveOutcome;
    mq_clear(thread_id: &ThreadId) -> ();
    mq_history_contains(thread_id: &ThreadId, id: MessageId) -> bool;
    finalize_child_terminal(child: &ThreadId, status: AgentStatus, work_state: WorkState, target: &ThreadId, message: MqInput) -> MqEnqueueOutcome;
    settle_terminal_without_result(child: &ThreadId, status: AgentStatus, work_state: WorkState) -> TerminalSettlementOutcome;
    settle_retained_mq(thread_id: &ThreadId, reminders: &[peri_acp_types::session::RetainedReminder], rows: &[MqEntry]) -> ();
}

async fn publication_config(
    tmp: &tempfile::TempDir,
    startup: &Path,
    faults: Arc<PublicationFaults>,
) -> AcpServerConfig {
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "key", "model"),
    );
    let provider = LlmProvider::from_config(&config).unwrap();
    let inner =
        peri_agent::resources::open_session_resources_with(Some(tmp.path().join("threads.db")))
            .await
            .unwrap();
    let resources: Arc<dyn SessionResources> = Arc::new(FaultResources { inner, faults });
    let mut cfg =
        crate::host::requests::tests::build_server_config(config, provider, tmp, resources).await;
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: startup.to_string_lossy().into_owned(),
        bare: false,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    cfg
}

async fn create_source(
    cfg: &AcpServerConfig,
    target: &Path,
) -> (HashMap<String, SessionState>, String, Transport) {
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let created = with_board_startup(
        Ok(()),
        crate::host::requests::handle_request(
            "session/new",
            &json!({"cwd": target.to_string_lossy()}),
            cfg,
            &mut sessions,
            &transport,
        ),
    )
    .await
    .expect("coordinator source session/new must succeed");
    let id = created["sessionId"]
        .as_str()
        .expect("session/new response carries session id")
        .to_owned();
    (sessions, id, transport)
}

async fn release_hook(target: &Path, expected_id: &str) {
    // 先取证再放行。迟到或属于源会话的 hook 都不能证明目标关闭时仍在飞。
    let started = std::fs::read(target.join("session-end.json"));
    let finished = target.join("session-end-finished");
    let already_finished = finished.exists();
    std::fs::write(target.join("release"), "go").unwrap();
    let input: serde_json::Value =
        serde_json::from_slice(&started.expect("SessionEnd must start before the request returns"))
            .unwrap();
    assert_eq!(input["session_id"], expected_id);
    assert!(!already_finished);
    tokio::time::timeout(Duration::from_secs(5), async {
        while !finished.exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("SessionEnd must exit after release");
}

fn assert_unregistered(cfg: &AcpServerConfig, id: &str) {
    assert!(
        cfg.session_manager.get_session(id).is_none(),
        "leaked session {id}"
    );
    assert!(
        !cfg.session_manager.caps_registry().contains_key(id),
        "leaked caps for {id}"
    );
}

fn assert_only_source(
    cfg: &AcpServerConfig,
    states: &HashMap<String, SessionState>,
    source: &str,
    target: &str,
) {
    assert!(states.contains_key(source));
    assert!(cfg.session_manager.get_session(source).is_some());
    assert!(!states.contains_key(target), "failed fork must not go live");
    assert_unregistered(cfg, target);
}

#[tokio::test]
#[serial]
async fn session_new_consumer_startup_failure_preserves_error_and_committed_draft() {
    const RESERVED: &str = "0192f0c4-1c2a-7a5b-8f00-000000000101";
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let _home = hermetic_home(&tmp);

    let faults = PublicationFaults::new();
    let mut cfg = publication_config(&tmp, &startup, faults.clone()).await;
    cfg.reserved_root_session_id = true;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let error = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::handle_request(
            "session/new",
            &json!({
                "cwd": target.to_string_lossy(),
                "_meta": {"peri.rootSessionId": RESERVED}
            }),
            &cfg,
            &mut sessions,
            &transport,
        ),
    )
    .await
    .expect_err("session/new must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("committed frozen snapshot"),
        "cleanup conflict must not mask the original error: {error:?}"
    );
    assert_ne!(error.code, -32010, "must not report the cleanup conflict");
    assert!(sessions.is_empty(), "failed publication must not go live");
    assert_unregistered(&cfg, RESERVED);
    assert!(
        faults.abandoned().is_empty(),
        "must not abandon a committed draft"
    );
    let snapshot = cfg
        .session_resources
        .load_session_snapshot(&RESERVED.to_owned())
        .await
        .expect("committed unpublished draft must be retained");
    assert!(
        matches!(snapshot.frozen, FrozenState::Present(_)),
        "draft must retain its committed frozen snapshot: {:?}",
        snapshot.frozen
    );
}

#[tokio::test]
#[serial]
async fn session_new_shutdown_unconfirmed_preserves_original_error() {
    const RESERVED: &str = "0192f0c4-1c2a-7a5b-8f00-000000000102";
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    write_hanging_session_end_hook(&target);
    let _home = hermetic_home(&tmp);

    let faults = PublicationFaults::new();
    let mut cfg = publication_config(&tmp, &startup, faults.clone()).await;
    cfg.reserved_root_session_id = true;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let result = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::handle_request(
            "session/new",
            &json!({
                "cwd": target.to_string_lossy(),
                "_meta": {"peri.rootSessionId": RESERVED}
            }),
            &cfg,
            &mut sessions,
            &transport,
        ),
    )
    .await;
    release_hook(&target, RESERVED).await;
    let error = result.expect_err("session/new must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("did not confirm shutdown"),
        "shutdown failure must not mask the original error: {error:?}"
    );
    assert!(sessions.is_empty());
    assert_unregistered(&cfg, RESERVED);
    assert!(
        faults.abandoned().is_empty(),
        "must not abandon a committed draft"
    );
    let snapshot = cfg
        .session_resources
        .load_session_snapshot(&RESERVED.to_owned())
        .await
        .expect("unconfirmed shutdown must keep the committed draft");
    assert!(matches!(snapshot.frozen, FrozenState::Present(_)));
}

#[tokio::test]
#[serial]
async fn handle_fork_shutdown_unconfirmed_preserves_original_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    write_hanging_session_end_hook(&target);
    let _home = hermetic_home(&tmp);
    let faults = PublicationFaults::new();
    let cfg = publication_config(&tmp, &startup, faults.clone()).await;
    let (mut sessions, source, transport) = create_source(&cfg, &target).await;

    let result = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::handle_request(
            "session/fork",
            &json!({"sessionId": source}),
            &cfg,
            &mut sessions,
            &transport,
        ),
    )
    .await;
    release_hook(&target, &faults.target_id()).await;
    let error = result.expect_err("fork must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("did not confirm shutdown"),
        "shutdown failure must not mask the original error: {error:?}"
    );
    assert!(
        faults.abandoned().is_empty(),
        "unconfirmed drain must skip abandon"
    );
    let target_id = faults.target_id();
    assert_only_source(&cfg, &sessions, &source, &target_id);
    let snapshot = cfg
        .session_resources
        .load_session_snapshot(&target_id)
        .await
        .expect("unconfirmed shutdown must keep the unpublished fork row");
    assert!(matches!(snapshot.frozen, FrozenState::Present(_)));
}

#[tokio::test]
#[serial]
async fn handle_fork_abandon_failure_preserves_original_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let _home = hermetic_home(&tmp);
    let faults = PublicationFaults::new();
    faults.fail_abandon.store(true, Ordering::Release);
    let cfg = publication_config(&tmp, &startup, faults.clone()).await;
    let (mut sessions, source, transport) = create_source(&cfg, &target).await;

    let error = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::handle_request(
            "session/fork",
            &json!({"sessionId": source}),
            &cfg,
            &mut sessions,
            &transport,
        ),
    )
    .await
    .expect_err("fork must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("injected: abandon failed"),
        "abandon failure must not mask the original error: {error:?}"
    );
    let target_id = faults.target_id();
    assert_only_source(&cfg, &sessions, &source, &target_id);
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    let snapshot = cfg
        .session_resources
        .load_session_snapshot(&target_id)
        .await
        .expect("failed abandon must leave the target recoverable");
    assert!(matches!(snapshot.frozen, FrozenState::Present(_)));
}

#[tokio::test]
#[serial]
async fn handle_fork_shared_shutdown_unconfirmed_preserves_original_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    write_hanging_session_end_hook(&target);
    let _home = hermetic_home(&tmp);
    let faults = PublicationFaults::new();
    let cfg = publication_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let result = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::session_lifecycle::handle_fork_shared(
            &json!({"sessionId": source}),
            &cfg,
            &sessions,
            &transport,
        ),
    )
    .await;
    release_hook(&target, &faults.target_id()).await;
    let error = result.expect_err("shared fork must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("did not confirm shutdown"),
        "shutdown failure must not mask the original error: {error:?}"
    );
    assert!(
        faults.abandoned().is_empty(),
        "unconfirmed drain must skip abandon"
    );
    let target_id = faults.target_id();
    assert_only_source(&cfg, &*sessions.lock().await, &source, &target_id);
    let snapshot = cfg
        .session_resources
        .load_session_snapshot(&target_id)
        .await
        .expect("unconfirmed shutdown must keep the unpublished fork row");
    assert!(matches!(snapshot.frozen, FrozenState::Present(_)));
}

#[tokio::test]
#[serial]
async fn handle_fork_shared_abandon_failure_preserves_original_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let _home = hermetic_home(&tmp);
    let faults = PublicationFaults::new();
    faults.fail_abandon.store(true, Ordering::Release);
    let cfg = publication_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let error = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::session_lifecycle::handle_fork_shared(
            &json!({"sessionId": source}),
            &cfg,
            &sessions,
            &transport,
        ),
    )
    .await
    .expect_err("shared fork must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("injected: abandon failed"),
        "abandon failure must not mask the original error: {error:?}"
    );
    let target_id = faults.target_id();
    assert_only_source(&cfg, &*sessions.lock().await, &source, &target_id);
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    let snapshot = cfg
        .session_resources
        .load_session_snapshot(&target_id)
        .await
        .expect("failed abandon must leave the target recoverable");
    assert!(matches!(snapshot.frozen, FrozenState::Present(_)));
}

/// fork 补偿使用 `abandon_initialization`（整条删除目标行），不会落入 committed-frozen Conflict。
#[tokio::test]
#[serial]
async fn handle_fork_shared_attach_failure_deletes_fork_target_row() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let _home = hermetic_home(&tmp);
    let faults = PublicationFaults::new();
    let cfg = publication_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let error = with_board_startup(
        Err(INJECTED_CONSUMER_FAILURE),
        crate::host::requests::session_lifecycle::handle_fork_shared(
            &json!({"sessionId": source}),
            &cfg,
            &sessions,
            &transport,
        ),
    )
    .await
    .expect_err("shared fork must fail on the injected consumer startup failure");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(
        error.message.contains(INJECTED_CONSUMER_FAILURE),
        "{error:?}"
    );
    assert!(
        !error.message.contains("committed frozen snapshot"),
        "{error:?}"
    );
    let target_id = faults.target_id();
    assert_only_source(&cfg, &*sessions.lock().await, &source, &target_id);
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    let Err(missing) = cfg
        .session_resources
        .load_session_snapshot(&target_id)
        .await
    else {
        panic!("successful fork compensation must delete the target row");
    };
    assert!(
        matches!(missing.kind(), SessionResourceErrorKind::NotFound),
        "{missing:?}"
    );
}

#[tokio::test]
#[serial]
async fn handle_fork_shared_live_conflict_preserves_retry_error_when_abandon_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let _home = hermetic_home(&tmp);
    let faults = PublicationFaults::new();
    faults.fail_abandon.store(true, Ordering::Release);
    faults.inject_live_target.store(true, Ordering::Release);
    let cfg = publication_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let error = with_board_startup(
        Ok(()),
        crate::host::requests::session_lifecycle::handle_fork_shared(
            &json!({"sessionId": source}),
            &cfg,
            &sessions,
            &transport,
        ),
    )
    .await
    .expect_err("concurrently live target must reject the fork");

    assert_eq!(error.code, -32010, "{error:?}");
    assert!(
        error
            .message
            .contains("fork target became live concurrently; retry the fork"),
        "abandon failure must not mask the concurrent-live error: {error:?}"
    );
    let target_id = faults.target_id();
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    assert_unregistered(&cfg, &target_id);
    let states = sessions.lock().await;
    assert!(states.contains_key(&source));
    let live = states
        .get(&target_id)
        .expect("concurrently published target must survive");
    assert!(live.is_view_only());
    assert_eq!(Some(&live.session_generation), faults.live_generation.get());
}
