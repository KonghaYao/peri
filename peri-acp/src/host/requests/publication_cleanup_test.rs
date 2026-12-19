//! 发布失败清理不得覆盖原始错误（P1）。
//!
//! 第二个宿主对同一项目根启动时，Board lease 由另一宿主持有：`session/new` / `session/fork`
//! 在 P5 提交 frozen 之后的 consumer 挂载阶段失败。清理阶段的 `abandon` 会因「已提交 frozen
//! 的草稿不可撤销」返回 typed Conflict，`shutdown` 未确认与 fork 补偿失败也会返回自身错误；
//! 这些清理错误都不得覆盖真实的启动错误。fork 的并发 live 分支同理。
#![cfg(unix)]

use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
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
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::provider::LlmProvider;
use crate::transport::AcpTransport;

type Transport = Arc<dyn AcpTransport>;
type SharedSessionStates = Mutex<Option<Weak<tokio::sync::Mutex<HashMap<String, SessionState>>>>>;

const BOARD_SCHEMA: &str = "
CREATE TABLE boards (
    board_id TEXT PRIMARY KEY,
    owner_id TEXT, generation INTEGER NOT NULL DEFAULT 0 CHECK(generation>=0),
    expires_ms INTEGER,
    CHECK ((owner_id IS NULL) = (expires_ms IS NULL))
) STRICT;
CREATE TABLE board_state (
    board_id TEXT PRIMARY KEY REFERENCES boards ON DELETE CASCADE,
    revision INTEGER NOT NULL CHECK(revision>=0), body BLOB NOT NULL
) STRICT;
CREATE TABLE board_events (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK(seq>0), body BLOB NOT NULL,
    PRIMARY KEY (board_id, seq)
) STRICT;
CREATE TABLE peri_plan (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    session_id TEXT NOT NULL, request_id TEXT NOT NULL,
    digest TEXT NOT NULL, channel TEXT NOT NULL,
    phase TEXT NOT NULL CHECK (phase IN ('open','paused','canceled')),
    PRIMARY KEY (board_id, session_id, request_id)
) STRICT;
CREATE TABLE peri_attempt (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    task_id TEXT NOT NULL, epoch INTEGER NOT NULL CHECK (epoch > 0),
    claim_key TEXT NOT NULL, actor TEXT NOT NULL, revision INTEGER NOT NULL,
    started_ms INTEGER NOT NULL, ended_ms INTEGER,
    proof BLOB, settlement_digest TEXT,
    outcome TEXT CHECK (outcome IN ('completed','failed','blocked','ready','canceled')),
    PRIMARY KEY (board_id, task_id, epoch), UNIQUE (board_id, claim_key),
    CHECK ((outcome IS NULL) = (ended_ms IS NULL)),
    CHECK ((outcome IS NULL) = (proof IS NOT NULL)),
    CHECK ((outcome IS NOT NULL AND outcome != 'canceled') = (settlement_digest IS NOT NULL))
) STRICT;
CREATE UNIQUE INDEX peri_live_attempt ON peri_attempt(board_id, task_id) WHERE ended_ms IS NULL;
CREATE TABLE peri_result (
    board_id TEXT NOT NULL, task_id TEXT NOT NULL, epoch INTEGER NOT NULL,
    body BLOB NOT NULL CHECK (length(body) > 0),
    PRIMARY KEY (board_id, task_id, epoch),
    FOREIGN KEY (board_id, task_id, epoch)
        REFERENCES peri_attempt(board_id, task_id, epoch) ON DELETE CASCADE
        DEFERRABLE INITIALLY DEFERRED
) STRICT;
CREATE TABLE peri_member (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    actor TEXT NOT NULL,
    joined_generation INTEGER NOT NULL,
    inbox_cursor INTEGER NOT NULL,
    watch_channel TEXT, watch_since INTEGER, scan_seq INTEGER,
    PRIMARY KEY (board_id, actor), UNIQUE (board_id, scan_seq),
    CHECK ((watch_channel IS NULL) = (watch_since IS NULL))
) STRICT;
CREATE TABLE peri_feed (
    board_id TEXT PRIMARY KEY REFERENCES boards ON DELETE CASCADE,
    event_cursor TEXT NOT NULL DEFAULT '0',
    generation INTEGER NOT NULL DEFAULT 0
) STRICT;
CREATE TABLE peri_delivery (
    board_id TEXT NOT NULL REFERENCES boards ON DELETE CASCADE,
    session_id TEXT NOT NULL, delivery_id TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN ('pending','acked')),
    actor TEXT, task_id TEXT, message_id TEXT,
    PRIMARY KEY (board_id, session_id, delivery_id),
    CHECK ((state = 'pending' AND actor IS NOT NULL AND task_id IS NOT NULL AND message_id IS NOT NULL)
        OR (state = 'acked' AND actor IS NULL AND task_id IS NULL AND message_id IS NULL))
) STRICT;
";

const ACTIVE_OWNER: &str = "project Board has an active owner in another host";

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
    // 先留下启动标记，测试据此断言 SessionEnd 真的在飞、shutdown 走的是 5s 超时
    // 未确认分支，而不是因为 hook 未启动而偶然通过。
    let marker = target.join("session-end-started");
    let release = target.join("release");
    let command = format!(
        "touch '{}'; while [ ! -f '{}' ]; do sleep 0.02; done",
        marker.display(),
        release.display()
    );
    let settings = json!({
        "hooks": {
            "SessionEnd": [{
                "hooks": [{
                    "type": "command",
                    "command": command,
                    "async": true,
                    "timeout": 10
                }]
            }]
        }
    });
    std::fs::write(claude.join("settings.json"), settings.to_string()).unwrap();
}

fn board_id_for(root: &Path) -> String {
    use sha2::{Digest, Sha256};
    let root = root.canonicalize().unwrap();
    Sha256::digest(root.as_os_str().as_encoded_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// 在独立 HOME 里预置一个「另一宿主仍持有 lease」的合法 PERB 库。
async fn seed_active_board_owner(home: &Path, root: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let data = home.join(".peri");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o700)).unwrap();
    let db_path = data.join("board.sqlite");
    use sqlx::Connection as _;
    let mut connection = sqlx::SqliteConnection::connect_with(
        &sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&db_path)
            .create_if_missing(true),
    )
    .await
    .unwrap();
    sqlx::raw_sql(BOARD_SCHEMA)
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("PRAGMA application_id = 1346720322")
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("PRAGMA user_version = 1")
        .execute(&mut connection)
        .await
        .unwrap();
    let board_id = board_id_for(root);
    let expires_ms = chrono::Utc::now().timestamp_millis() + 3_600_000;
    sqlx::query(
        "INSERT INTO boards(board_id, owner_id, generation, expires_ms)
         VALUES (?1, 'other-host', 1, ?2)",
    )
    .bind(&board_id)
    .bind(expires_ms)
    .execute(&mut connection)
    .await
    .unwrap();
    sqlx::query("INSERT INTO board_state(board_id, revision, body) VALUES (?1, 0, ?2)")
        .bind(&board_id)
        .bind(vec![0u8])
        .execute(&mut connection)
        .await
        .unwrap();
    sqlx::query("INSERT INTO peri_feed(board_id) VALUES (?1)")
        .bind(&board_id)
        .execute(&mut connection)
        .await
        .unwrap();
    drop(connection);
    std::fs::set_permissions(&db_path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

async fn base_config(tmp: &tempfile::TempDir, startup: &Path) -> AcpServerConfig {
    let config = crate::host::requests::tests::make_peri_config_with_provider(
        crate::host::requests::tests::make_provider_config("test", "openai", "key", "model"),
    );
    let provider = LlmProvider::from_config(&config).unwrap();
    let mut cfg = crate::host::requests::tests::make_server_config(config, provider, tmp).await;
    cfg.workspace_assembly = Some(crate::host::assemble::WorkspaceAssembly {
        startup_cwd: startup.to_string_lossy().into_owned(),
        bare: false,
        drive_cron_tick: false,
        mcp_profile: peri_middlewares::mcp::apps::McpCapabilityProfile::disabled(),
        capabilities: Default::default(),
    });
    cfg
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

/// 真实 SQLite 门面 + 可控 fork 故障注入：捕获目标身份并在需要时让补偿失败/插入并发态。
struct ForkFaults {
    target_id: Mutex<Option<ThreadId>>,
    abandoned: Mutex<Vec<ThreadId>>,
    fail_abandon: AtomicBool,
    inject_live_target: AtomicBool,
    shared: SharedSessionStates,
}

impl ForkFaults {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            target_id: Mutex::new(None),
            abandoned: Mutex::new(Vec::new()),
            fail_abandon: AtomicBool::new(false),
            inject_live_target: AtomicBool::new(false),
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
    faults: Arc<ForkFaults>,
}

macro_rules! forward_session_resources_except_fork {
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
                    let shared = self.faults.shared.lock().unwrap().clone();
                    if let Some(sessions) = shared.and_then(|weak| weak.upgrade()) {
                        let mut states = sessions.lock().await;
                        states.insert(
                            fork.target.thread_id.clone(),
                            SessionState::view_only(
                                fork.target.thread_id.clone(),
                                fork.target.thread_id.clone(),
                                fork.target.meta.cwd.clone(),
                            ),
                        );
                    }
                }
                Ok(())
            }
        }
    };
}

forward_session_resources_except_fork! {
    inspect_availability(session: Option<&ThreadId>) -> SessionAvailability;
    resolve_workspace(cwd: &std::path::Path) -> ResolvedWorkspace;
    validate_session(id: &ThreadId, workspace: &ResolvedWorkspace) -> ();
    finish_close(id: &ThreadId) -> ();
    close_settlement(id: &ThreadId) -> CloseSettlement;
    create_session(input: &NewSession) -> ();
    begin_initialization(draft: &NewSessionDraft) -> Arc<dyn SessionInitialization>;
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

async fn fork_config(
    tmp: &tempfile::TempDir,
    startup: &Path,
    faults: Arc<ForkFaults>,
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
    let created = crate::host::requests::handle_request(
        "session/new",
        &json!({"cwd": target.to_string_lossy()}),
        cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect("coordinator source session/new must succeed");
    let id = created["sessionId"]
        .as_str()
        .expect("session/new response carries session id")
        .to_owned();
    (sessions, id, transport)
}

fn release_hook(target: &Path) {
    std::fs::write(target.join("release"), "go").unwrap();
}

#[tokio::test]
#[serial]
async fn session_new_active_board_owner_preserves_error_and_committed_draft() {
    const RESERVED: &str = "0192f0c4-1c2a-7a5b-8f00-000000000101";
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    seed_active_board_owner(&home, &target).await;
    let _home = HomeDirGuard::set(&home);

    let mut cfg = base_config(&tmp, &startup).await;
    cfg.reserved_root_session_id = true;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let error = crate::host::requests::handle_request(
        "session/new",
        &json!({
            "cwd": target.to_string_lossy(),
            "_meta": {"peri.rootSessionId": RESERVED}
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("second host must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("committed frozen snapshot"),
        "cleanup conflict must not mask the original error: {error:?}"
    );
    assert_ne!(error.code, -32010, "must not report the cleanup conflict");
    assert!(sessions.is_empty(), "failed publication must not go live");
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
    let home = tmp.path().join("home");
    std::fs::create_dir(&home).unwrap();
    seed_active_board_owner(&home, &target).await;
    let _home = HomeDirGuard::set(&home);

    let mut cfg = base_config(&tmp, &startup).await;
    cfg.reserved_root_session_id = true;
    let transport: Transport = Arc::new(MockTransport::default());
    let mut sessions = HashMap::new();
    let result = crate::host::requests::handle_request(
        "session/new",
        &json!({
            "cwd": target.to_string_lossy(),
            "_meta": {"peri.rootSessionId": RESERVED}
        }),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await;
    release_hook(&target);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        target.join("session-end-started").exists(),
        "SessionEnd hook must have started so shutdown times out unconfirmed"
    );
    let error = result.expect_err("second host must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("did not confirm shutdown"),
        "shutdown failure must not mask the original error: {error:?}"
    );
    assert!(sessions.is_empty());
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
    let home_a = tmp.path().join("home-a");
    std::fs::create_dir(&home_a).unwrap();
    let _home_a = HomeDirGuard::set(&home_a);
    let faults = ForkFaults::new();
    let cfg = fork_config(&tmp, &startup, faults.clone()).await;
    let (mut sessions, source, transport) = create_source(&cfg, &target).await;

    let home_b = tmp.path().join("home-b");
    std::fs::create_dir(&home_b).unwrap();
    seed_active_board_owner(&home_b, &target).await;
    let _home_b = HomeDirGuard::set(&home_b);
    let result = crate::host::requests::handle_request(
        "session/fork",
        &json!({"sessionId": source}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await;
    release_hook(&target);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        target.join("session-end-started").exists(),
        "SessionEnd hook must have started so shutdown times out unconfirmed"
    );
    let error = result.expect_err("fork must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("did not confirm shutdown"),
        "shutdown failure must not mask the original error: {error:?}"
    );
    assert!(sessions.contains_key(&source));
    assert!(
        faults.abandoned().is_empty(),
        "unconfirmed drain must skip abandon"
    );
    let target_id = faults.target_id();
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
    let home_a = tmp.path().join("home-a");
    std::fs::create_dir(&home_a).unwrap();
    let _home_a = HomeDirGuard::set(&home_a);
    let faults = ForkFaults::new();
    faults.fail_abandon.store(true, Ordering::Release);
    let cfg = fork_config(&tmp, &startup, faults.clone()).await;
    let (mut sessions, source, transport) = create_source(&cfg, &target).await;

    let home_b = tmp.path().join("home-b");
    std::fs::create_dir(&home_b).unwrap();
    seed_active_board_owner(&home_b, &target).await;
    let _home_b = HomeDirGuard::set(&home_b);
    let error = crate::host::requests::handle_request(
        "session/fork",
        &json!({"sessionId": source}),
        &cfg,
        &mut sessions,
        &transport,
    )
    .await
    .expect_err("fork must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("injected: abandon failed"),
        "abandon failure must not mask the original error: {error:?}"
    );
    let target_id = faults.target_id();
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    assert!(sessions.contains_key(&source));
    assert!(
        cfg.session_resources
            .load_session_snapshot(&target_id)
            .await
            .is_ok(),
        "failed abandon leaves the target row for explicit recovery"
    );
}

#[tokio::test]
#[serial]
async fn handle_fork_shared_shutdown_unconfirmed_preserves_original_error() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    write_hanging_session_end_hook(&target);
    let home_a = tmp.path().join("home-a");
    std::fs::create_dir(&home_a).unwrap();
    let _home_a = HomeDirGuard::set(&home_a);
    let faults = ForkFaults::new();
    let cfg = fork_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let home_b = tmp.path().join("home-b");
    std::fs::create_dir(&home_b).unwrap();
    seed_active_board_owner(&home_b, &target).await;
    let _home_b = HomeDirGuard::set(&home_b);
    let result = crate::host::requests::session_lifecycle::handle_fork_shared(
        &json!({"sessionId": source}),
        &cfg,
        &sessions,
        &transport,
    )
    .await;
    release_hook(&target);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert!(
        target.join("session-end-started").exists(),
        "SessionEnd hook must have started so shutdown times out unconfirmed"
    );
    let error = result.expect_err("shared fork must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("did not confirm shutdown"),
        "shutdown failure must not mask the original error: {error:?}"
    );
    assert!(sessions.lock().await.contains_key(&source));
    assert!(
        faults.abandoned().is_empty(),
        "unconfirmed drain must skip abandon"
    );
    let target_id = faults.target_id();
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
    let home_a = tmp.path().join("home-a");
    std::fs::create_dir(&home_a).unwrap();
    let _home_a = HomeDirGuard::set(&home_a);
    let faults = ForkFaults::new();
    faults.fail_abandon.store(true, Ordering::Release);
    let cfg = fork_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let home_b = tmp.path().join("home-b");
    std::fs::create_dir(&home_b).unwrap();
    seed_active_board_owner(&home_b, &target).await;
    let _home_b = HomeDirGuard::set(&home_b);
    let error = crate::host::requests::session_lifecycle::handle_fork_shared(
        &json!({"sessionId": source}),
        &cfg,
        &sessions,
        &transport,
    )
    .await
    .expect_err("shared fork must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("injected: abandon failed"),
        "abandon failure must not mask the original error: {error:?}"
    );
    let target_id = faults.target_id();
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    assert!(sessions.lock().await.contains_key(&source));
    assert!(
        cfg.session_resources
            .load_session_snapshot(&target_id)
            .await
            .is_ok(),
        "failed abandon leaves the target row for explicit recovery"
    );
}

/// fork 补偿使用 `abandon_initialization`（整条删除目标行），不会落入 committed-frozen Conflict。
#[tokio::test]
#[serial]
async fn handle_fork_shared_attach_failure_deletes_fork_target_row() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let home_a = tmp.path().join("home-a");
    std::fs::create_dir(&home_a).unwrap();
    let _home_a = HomeDirGuard::set(&home_a);
    let faults = ForkFaults::new();
    let cfg = fork_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let home_b = tmp.path().join("home-b");
    std::fs::create_dir(&home_b).unwrap();
    seed_active_board_owner(&home_b, &target).await;
    let _home_b = HomeDirGuard::set(&home_b);
    let error = crate::host::requests::session_lifecycle::handle_fork_shared(
        &json!({"sessionId": source}),
        &cfg,
        &sessions,
        &transport,
    )
    .await
    .expect_err("shared fork must fail on the active Board owner");

    assert_eq!(error.code, -32603, "{error:?}");
    assert!(error.message.contains(ACTIVE_OWNER), "{error:?}");
    assert!(
        !error.message.contains("committed frozen snapshot"),
        "{error:?}"
    );
    let target_id = faults.target_id();
    assert_eq!(faults.abandoned(), vec![target_id.clone()]);
    assert!(
        cfg.session_resources
            .load_session_snapshot(&target_id)
            .await
            .is_err(),
        "successful fork compensation must delete the target row"
    );
    assert!(sessions.lock().await.contains_key(&source));
}

#[tokio::test]
#[serial]
async fn handle_fork_shared_live_conflict_preserves_retry_error_when_abandon_fails() {
    let tmp = tempfile::tempdir().unwrap();
    let (startup, target) = create_target(&tmp);
    let home_a = tmp.path().join("home-a");
    std::fs::create_dir(&home_a).unwrap();
    let _home_a = HomeDirGuard::set(&home_a);
    let faults = ForkFaults::new();
    faults.fail_abandon.store(true, Ordering::Release);
    faults.inject_live_target.store(true, Ordering::Release);
    let cfg = fork_config(&tmp, &startup, faults.clone()).await;
    let (sessions, source, transport) = create_source(&cfg, &target).await;
    let sessions = Arc::new(tokio::sync::Mutex::new(sessions));
    *faults.shared.lock().unwrap() = Some(Arc::downgrade(&sessions));

    let error = crate::host::requests::session_lifecycle::handle_fork_shared(
        &json!({"sessionId": source}),
        &cfg,
        &sessions,
        &transport,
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
    let states = sessions.lock().await;
    assert!(states.contains_key(&source));
    assert!(
        states.contains_key(&target_id),
        "cleanup must not remove the concurrently published live target"
    );
}
