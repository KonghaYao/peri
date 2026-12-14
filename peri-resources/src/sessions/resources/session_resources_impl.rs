//! Leaf implementation for `crate::sessions::resources`.

use peri_acp_types::session_resources::history::TranscriptRestoreState;
use std::fmt::{self, Debug, Formatter};

use super::oauth_credentials;

pub(super) use std::collections::HashMap;
pub(super) use std::path::Path;
pub(super) use std::path::PathBuf;
pub(super) use std::sync::Arc;
pub(super) use std::time::Duration;

pub(super) use async_trait::async_trait;
pub(super) use peri_acp_types::history_page::{
    HistoryCursor, HistoryForwardCursor, HistoryPage, HistoryPageBounds, HistorySegment,
};
pub(super) use peri_acp_types::history_window::{
    HistoryBodyChunk, HistoryCommittedTail, HistoryReadTicket, HistorySource,
};
pub(super) use peri_acp_types::messages::MessageId;
pub(super) use peri_acp_types::session::{
    MqCancelOutcome, MqEnqueueOutcome, MqEntry, MqFilter, MqInput, MqReceiveOutcome,
    MqReceiveSelection,
};
pub(super) use peri_acp_types::session_resources::{
    AccessMode, ActiveSessionSnapshot, BindingRecheck, BindingState, ChildResumeClaim,
    ChildSnapshot, CloseSettlement, DataCapabilities, ExecutionAvailability, ForkSnapshot,
    FrozenSnapshotBytes, FrozenState, HistoryEntryMetadata, HistoryWindowPagePlan,
    HistoryWindowRows, NewSession, NewSessionDraft, PersistenceRecovery, RewindBoundary,
    RewindCandidate, RewindOutcome, SessionAvailability, SessionHistoryWindowBounds,
    SessionInitialization, SessionMetaPatch, SessionResourceError, SessionResourceErrorKind,
    SessionResourceResult, SessionResources, SessionSnapshot, TerminalSettlementOutcome,
};
pub(super) use peri_acp_types::store::{CompactionChange, MessageFlags, PersistedPayload};
pub(super) use peri_acp_types::thread::{AgentStatus, ThreadId, ThreadMeta, WorkState};
pub(super) use peri_acp_types::workspace::{
    ResolvedWorkspace, ScopedThreadPage, ScopedThreadQuery, SessionBinding, WorkspaceError,
};

pub(super) use super::super::data::{ensure_child_relation, ChildResumeRecord, SessionDataPort};
pub(super) use super::super::failure::{invalid_input, not_found};
pub(super) use super::super::local_port::LocalExecutionPort;
pub(super) use super::super::sqlite_store::execution_failure;
pub(super) use super::super::sqlite_store::{LocalExecution, ReadOnlyThreadStoreError};

pub(super) use super::claim::ChildResumeClaimHandle;
pub(super) use super::gate::MutationGate;
pub(super) use super::lifecycle::{Lifecycle, LifecycleState};

/// 排空与关闭的有界等待。
///
/// 本机写入是短事务（单条 SQL 或一个 `BEGIN IMMEDIATE`），超过这个预算说明有写入卡住；
/// 此时报告未结清，而不是无限期等待一个外部 future。
pub(super) const SETTLE_WAIT: Duration = Duration::from_secs(10);

/// 会话数据存放位置，用于选择工作区证据校验规则。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::sessions) enum SessionDataHome {
    LocalLibrary,
    RemoteStore,
}

pub(super) struct DraftInitialization {
    pub(super) id: ThreadId,
    pub(super) gate: MutationGate,
}

#[async_trait]
impl SessionInitialization for DraftInitialization {
    fn thread_id(&self) -> &ThreadId {
        &self.id
    }

    async fn commit_frozen(&self, frozen: &FrozenSnapshotBytes) -> SessionResourceResult<()> {
        self.gate
            .with_exclusive(&self.id, || {
                self.gate.data().commit_frozen(&self.id, frozen)
            })
            .await
    }

    async fn abandon(self: Arc<Self>) -> SessionResourceResult<()> {
        self.gate.ensure_session_write()?;
        self.gate
            .with_registration(&self.id, || {
                self.gate.data().revoke_unpublished_draft(&self.id)
            })
            .await
    }
}

/// 会话资源门面（生产实现）。
///
/// 构造即确定访问模式与后端：[`Self::open`] 写打开（必要时原地升级 schema），
/// [`Self::open_existing_read_only`] 只读打开（不建库、不建表、不建锁文件）。
pub struct SessionResourcesImpl {
    pub(super) gate: MutationGate,
    /// 关闭生命周期与 [`MutationGate`] 共享：`Closing` 起停止新写入，只有真实检查全部
    /// 结清并关闭数据面之后才确认 `Closed`（见 [`Self::close`]）。
    pub(super) lifecycle: Lifecycle,
    /// 串行化关闭确认：并发关闭必须依次看到真实结论，不能两个都「从头开始」而重复关闭
    /// 同一个连接，也不能把另一个调用的未确认状态当成成功。
    pub(super) close_confirm: tokio::sync::Mutex<()>,
    pub(super) credential_operations: Arc<tokio::sync::RwLock<()>>,
    /// 会话数据的存放位置：决定 `create_session` 是几次提交（见 [`SessionDataHome`]）。
    pub(super) home: SessionDataHome,
}

impl SessionResourcesImpl {
    pub(super) fn workspace_mismatch() -> SessionResourceError {
        SessionResourceError::new(SessionResourceErrorKind::Workspace(
            WorkspaceError::ExecutionBindingMismatch,
        ))
    }
}

// ─── 门面实现 ─────────────────────────────────────────────────────────────────

#[async_trait]
impl SessionResources for SessionResourcesImpl {
    fn oauth_credentials_for_workspace(
        &self,
        workspace_id: peri_acp_types::workspace::WorkspaceId,
    ) -> Option<Arc<dyn peri_acp_types::oauth_credentials::OAuthCredentialPort>> {
        self.gate
            .data()
            .clone()
            .oauth_credentials_for_workspace(workspace_id)
            .map(|inner| {
                Arc::new(oauth_credentials::LifecycleCredentials::new(
                    inner,
                    self.lifecycle.clone(),
                    self.credential_operations.clone(),
                ))
                    as Arc<dyn peri_acp_types::oauth_credentials::OAuthCredentialPort>
            })
    }
    // ── 能力与准入 ──

    async fn inspect_availability(
        &self,
        session: Option<&ThreadId>,
    ) -> SessionResourceResult<SessionAvailability> {
        let read_only = self.gate.local().is_read_only();
        let access = if read_only {
            AccessMode::ReadOnly
        } else {
            AccessMode::ReadWrite
        };
        let capabilities = if read_only {
            DataCapabilities::HistoryReadOnly
        } else {
            DataCapabilities::Complete
        };
        let execution = match session {
            None => None,
            Some(id) => Some(self.execution_availability(id).await?),
        };
        Ok(SessionAvailability {
            access,
            capabilities,
            execution,
        })
    }

    async fn resolve_workspace(&self, cwd: &Path) -> SessionResourceResult<ResolvedWorkspace> {
        self.gate.ensure_registration_write()?;
        self.gate
            .local()
            .resolve_workspace(cwd)
            .await
            .map_err(execution_failure)
    }

    async fn validate_session(
        &self,
        id: &ThreadId,
        workspace: &ResolvedWorkspace,
    ) -> SessionResourceResult<()> {
        // 一次准入的权威复核：归属关系与执行目录可用性（文件对象身份不参与准入）。
        let resolved = self.recheck_binding_of(id, true).await?;
        if !resolved.same_execution_binding(workspace) {
            return Err(Self::workspace_mismatch());
        }
        Ok(())
    }

    async fn finish_close(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.gate.ensure_recovery_write()?;
        self.gate.finish_close(id).await
    }

    async fn close_settlement(&self, id: &ThreadId) -> SessionResourceResult<CloseSettlement> {
        self.gate.ensure_recovery_permitted()?;
        self.gate.data().close_settlement(id).await
    }

    // ── 创建与接纳 ──

    async fn create_session(&self, input: &NewSession) -> SessionResourceResult<()> {
        self.gate.ensure_registration_write()?;
        if self.gate.data().session_exists(&input.thread_id).await? {
            return self.admit_saved_creation(input).await;
        }
        let workspace = self.recheck_binding(Some(&input.binding), false).await?;
        self.gate
            .with_registration(&input.thread_id, || {
                self.gate
                    .data()
                    .save_new_session_in_workspace(input, &workspace)
            })
            .await?;
        self.admit_saved_creation(input).await
    }

    async fn abandon_initialization(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.gate.ensure_session_write()?;
        self.gate
            .with_registration(id, || self.gate.data().revoke_unpublished_session(id))
            .await
    }

    async fn begin_initialization(
        &self,
        draft: &NewSessionDraft,
    ) -> SessionResourceResult<Arc<dyn SessionInitialization>> {
        self.gate.ensure_registration_write()?;
        let workspace = self.recheck_binding(Some(&draft.binding), false).await?;
        self.gate
            .with_registration(&draft.thread_id, || {
                self.gate
                    .data()
                    .save_new_session_draft_in_workspace(draft, &workspace)
            })
            .await?;
        Ok(Arc::new(DraftInitialization {
            id: draft.thread_id.clone(),
            gate: self.gate.clone(),
        }))
    }

    async fn discard_incomplete_initialization(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.gate
            .with_exclusive(id, || async {
                if !matches!(
                    self.gate.data().load_binding(id).await?,
                    BindingState::Bound(_)
                ) {
                    return Err(SessionResourceError::conflict(
                        "session is not a bound draft",
                    ));
                }
                self.gate.data().revoke_unpublished_draft(id).await
            })
            .await
    }

    async fn adopt_legacy_session(
        &self,
        id: &ThreadId,
        saved_cwd: &str,
        workspace: &ResolvedWorkspace,
        frozen: &FrozenSnapshotBytes,
    ) -> SessionResourceResult<()> {
        self.gate.ensure_session_write()?;
        if matches!(self.home, SessionDataHome::RemoteStore) {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Unsupported,
            ));
        }
        self.gate
            .data()
            .adopt_legacy_session(id, saved_cwd, workspace, frozen)
            .await
    }

    async fn relink_unbound_session(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<ResolvedWorkspace> {
        SessionResourcesImpl::relink_unbound_session(self, id).await
    }

    // ── 读取 ──

    async fn load_session_snapshot(&self, id: &ThreadId) -> SessionResourceResult<SessionSnapshot> {
        let mut snapshot = self.gate.data().load_snapshot(id).await?;
        snapshot.binding = self.classify_binding(id, snapshot.binding).await?;
        Ok(snapshot)
    }

    async fn load_fork_snapshot(&self, id: &ThreadId) -> SessionResourceResult<SessionSnapshot> {
        let snapshot = self.load_session_snapshot(id).await?;
        super::super::archive_fork::expand(self, id, snapshot).await
    }

    async fn load_active_snapshot(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<ActiveSessionSnapshot> {
        // 与完整快照同一条分类规则：数据端只回答绑定事实，`LegacyConfirmed` 由门面判定。
        let mut snapshot = self.gate.data().load_active_snapshot(id).await?;
        snapshot.binding = self.classify_binding(id, snapshot.binding).await?;
        Ok(snapshot)
    }

    async fn load_transcript_restore_state(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<TranscriptRestoreState> {
        self.gate.data().load_transcript_restore_state(id).await
    }

    async fn load_frozen_state(&self, id: &ThreadId) -> SessionResourceResult<FrozenState> {
        self.gate.data().load_frozen_state(id).await
    }

    fn supports_history_window(&self) -> bool {
        self.gate.data().supports_history_window()
    }

    fn supports_history_v2(&self) -> bool {
        self.gate.data().supports_history_v2()
    }

    async fn load_session_binding(&self, id: &ThreadId) -> SessionResourceResult<BindingState> {
        let state = self.gate.data().load_binding(id).await?;
        self.classify_binding(id, state).await
    }

    async fn validate_bound_workspace(
        &self,
        id: &ThreadId,
        check: BindingRecheck,
    ) -> SessionResourceResult<ResolvedWorkspace> {
        self.load_workspace_for_session(id, check).await
    }

    async fn load_session_history(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<Vec<PersistedPayload>> {
        self.gate.data().load_session_history(id).await
    }

    async fn load_rewind_candidates(
        &self,
        id: &ThreadId,
        limit: usize,
    ) -> SessionResourceResult<Vec<RewindCandidate>> {
        self.gate.data().load_rewind_candidates(id, limit).await
    }

    async fn load_history_page(
        &self,
        id: &ThreadId,
        cursor: Option<&HistoryCursor>,
        limit: usize,
        byte_budget: usize,
    ) -> SessionResourceResult<HistoryPage> {
        self.gate
            .data()
            .load_history_page(id, cursor, limit, byte_budget)
            .await
    }

    async fn initial_history_anchor(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<(HistoryPageBounds, Option<MessageId>)> {
        self.gate.data().initial_history_anchor(id).await
    }

    async fn history_page_bounds(&self, id: &ThreadId) -> SessionResourceResult<HistoryPageBounds> {
        self.gate.data().history_page_bounds(id).await
    }

    async fn load_history_segment(
        &self,
        id: &ThreadId,
        cursor: Option<&HistoryForwardCursor>,
        limit: usize,
        byte_budget: usize,
    ) -> SessionResourceResult<HistorySegment> {
        self.gate
            .data()
            .load_history_segment(id, cursor, limit, byte_budget)
            .await
    }

    async fn history_window_bounds(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<SessionHistoryWindowBounds> {
        self.gate.data().history_window_bounds(id).await
    }

    async fn load_history_window_page(
        &self,
        id: &ThreadId,
        plan: &HistoryWindowPagePlan,
    ) -> SessionResourceResult<HistoryWindowRows> {
        self.gate.data().load_history_window_page(id, plan).await
    }

    async fn seek_history_window(
        &self,
        id: &ThreadId,
        source: HistorySource,
        anchor: MessageId,
        before_limit: usize,
        after_limit: usize,
        byte_budget: usize,
        committed_tail: &HistoryCommittedTail,
    ) -> SessionResourceResult<HistoryWindowRows> {
        self.gate
            .data()
            .seek_history_window(
                id,
                source,
                anchor,
                before_limit,
                after_limit,
                byte_budget,
                committed_tail,
            )
            .await
    }

    async fn read_history_entry_metadata(
        &self,
        id: &ThreadId,
        source: HistorySource,
        entry_id: MessageId,
        committed_tail: Option<&HistoryCommittedTail>,
        read_ticket: &HistoryReadTicket,
    ) -> SessionResourceResult<HistoryEntryMetadata> {
        self.gate
            .data()
            .read_history_entry_metadata(id, source, entry_id, committed_tail, read_ticket)
            .await
    }

    fn own_history_body_reader(
        &self,
    ) -> Option<&dyn peri_acp_types::session_resources::OwnHistoryBodyReader> {
        self.gate.data().own_history_body_reader()
    }

    async fn load_history_body_chunk(
        &self,
        id: &ThreadId,
        source: HistorySource,
        entry_id: MessageId,
        offset: u64,
        max_bytes: u32,
        committed_tail: Option<&HistoryCommittedTail>,
        read_ticket: &HistoryReadTicket,
    ) -> SessionResourceResult<HistoryBodyChunk> {
        self.gate
            .data()
            .load_history_body_chunk(
                id,
                source,
                entry_id,
                offset,
                max_bytes,
                committed_tail,
                read_ticket,
            )
            .await
    }

    async fn load_entry_positions(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<HashMap<MessageId, u64>> {
        self.gate.data().load_entry_positions(id).await
    }

    async fn inherited_archive_root(
        &self,
        id: &ThreadId,
        source: &ThreadId,
        anchor: MessageId,
    ) -> SessionResourceResult<peri_acp_types::context_archive::ArchiveRoot> {
        self.gate
            .data()
            .inherited_archive_root(id, source, anchor)
            .await
    }

    async fn read_archive_metadata(
        &self,
        id: &ThreadId,
        query: &peri_acp_types::context_archive::ArchiveMetadataQuery,
    ) -> SessionResourceResult<peri_acp_types::context_archive::ArchiveMetadataPage> {
        self.gate.data().read_archive_metadata(id, query).await
    }
    async fn read_archive_chunk(
        &self,
        id: &ThreadId,
        query: &peri_acp_types::context_archive::ArchiveChunkQuery,
    ) -> SessionResourceResult<peri_acp_types::context_archive::ArchiveChunk> {
        self.gate.data().read_archive_chunk(id, query).await
    }

    async fn read_archive_chunks(
        &self,
        id: &ThreadId,
        batch: &peri_acp_types::context_archive::ArchiveChunkBatch,
    ) -> SessionResourceResult<Vec<peri_acp_types::context_archive::ArchiveChunk>> {
        self.gate.data().read_archive_chunks(id, batch).await
    }

    async fn load_message_flags(
        &self,
        id: &ThreadId,
        ids: &[MessageId],
    ) -> SessionResourceResult<HashMap<MessageId, MessageFlags>> {
        self.gate.data().load_message_flags(id, ids).await
    }

    async fn load_session_meta(&self, id: &ThreadId) -> SessionResourceResult<ThreadMeta> {
        self.gate.data().load_meta(id).await
    }

    async fn load_recovery_scope(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<peri_acp_types::recovery::RecoveryScope> {
        self.gate.data().recovery_scope(id).await
    }

    async fn load_interrupted_threads(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<Vec<peri_acp_types::recovery::InterruptedThread>> {
        self.gate.data().interrupted_threads(id).await
    }

    async fn session_environment_id(&self, id: &ThreadId) -> SessionResourceResult<Option<String>> {
        self.gate.data().machine_id_of(id).await
    }
    async fn session_workspace_id(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<Option<peri_acp_types::workspace::WorkspaceId>> {
        self.gate.data().workspace_id_of(id).await
    }

    async fn list_machines(
        &self,
    ) -> SessionResourceResult<Vec<peri_acp_types::workspace::MachineInfo>> {
        self.gate.data().list_machines().await
    }

    async fn list_workspaces(
        &self,
        machine_id: &str,
    ) -> SessionResourceResult<Vec<peri_acp_types::workspace::WorkspaceInfo>> {
        self.gate.data().list_workspaces(machine_id).await
    }

    async fn rename_machine(&self, machine_id: &str, name: &str) -> SessionResourceResult<()> {
        self.gate.data().rename_machine(machine_id, name).await
    }

    async fn list_sessions(
        &self,
        query: &ScopedThreadQuery,
    ) -> SessionResourceResult<ScopedThreadPage> {
        self.gate.data().list_sessions(query).await
    }

    async fn list_archived_sessions(
        &self,
        query: &ScopedThreadQuery,
    ) -> SessionResourceResult<ScopedThreadPage> {
        self.gate.data().list_archived_sessions(query).await
    }

    async fn set_session_archived(
        &self,
        id: &ThreadId,
        archived: bool,
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().set_session_archived(id, archived))
            .await
    }

    async fn list_children(&self, parent: &ThreadId) -> SessionResourceResult<Vec<ThreadMeta>> {
        self.gate.data().list_children(parent).await
    }

    async fn list_session_tree(&self, root: &ThreadId) -> SessionResourceResult<Vec<ThreadMeta>> {
        self.gate.data().list_session_tree(root).await
    }

    // ── 写入 ──

    async fn append_history(
        &self,
        id: &ThreadId,
        payloads: &[PersistedPayload],
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().append_history(id, payloads))
            .await
    }

    async fn append_reminder_if_absent(
        &self,
        id: &ThreadId,
        message_id: MessageId,
        reminder: &peri_acp_types::system_reminder::TrustedSystemReminder,
    ) -> SessionResourceResult<bool> {
        self.gate
            .with_mutation(id, || {
                self.gate
                    .data()
                    .append_reminder_if_absent(id, message_id, reminder)
            })
            .await
    }

    async fn mark_session_closing(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().mark_session_closing(id))
            .await
    }

    async fn is_session_closing(&self, id: &ThreadId) -> SessionResourceResult<bool> {
        self.gate.data().is_session_closing(id).await
    }

    async fn save_fork(&self, fork: &ForkSnapshot) -> SessionResourceResult<()> {
        self.gate.ensure_registration_write()?;
        let data = self.gate.data();
        if !data.session_exists(&fork.source_id).await? {
            return Err(not_found());
        }
        if data.session_exists(&fork.target.thread_id).await? {
            return self.admit_saved_creation(&fork.target).await;
        }
        let workspace = self
            .recheck_binding(Some(&fork.target.binding), false)
            .await?;
        self.gate
            .with_registration(&fork.target.thread_id, || {
                self.gate.data().save_fork_in_workspace(fork, &workspace)
            })
            .await?;
        self.admit_saved_creation(&fork.target).await
    }

    async fn save_child(&self, child: &ChildSnapshot) -> SessionResourceResult<()> {
        ensure_child_relation(child)?;
        self.gate.ensure_registration_write()?;
        self.recheck_binding(Some(&child.target.binding), false)
            .await?;
        self.gate
            .with_mutation(&child.root_id, || self.gate.data().save_child(child))
            .await
    }

    async fn claim_child_resume(
        &self,
        child: &ThreadId,
        root: &ThreadId,
    ) -> SessionResourceResult<Box<dyn ChildResumeClaim>> {
        self.gate.ensure_session_write()?;
        if self.gate.data().session_root(child).await? != *root {
            return Err(invalid_input(
                "child session does not belong to the claimed root",
            ));
        }
        // 认领在写侧门禁内完成「读状态 + 读工作意图 + 分配世代 + 写 active」：并发
        // 认领里只有一个能看到非 active；工作意图与状态在补偿时也要一起恢复。
        let (previous, previous_work_state, claim_nonce) = self
            .gate
            .with_exclusive(root, || async {
                let previous = self.gate.data().load_child_resume_record(child).await?;
                if previous.status.is_active() {
                    return Err(invalid_input("child session is still active"));
                }
                let previous_work_state = self.gate.data().load_meta(child).await?.work_state;
                self.gate
                    .data()
                    .store_child_resume_record(
                        child,
                        &ChildResumeRecord {
                            status: AgentStatus::Active,
                            claimed: true,
                        },
                    )
                    .await?;
                // 写入成功后才登记世代：失败的认领不会让旧 handle 失去补偿资格。
                let claim_nonce = self.gate.issue_claim(child);
                Ok((previous, previous_work_state, claim_nonce))
            })
            .await?;
        Ok(Box::new(ChildResumeClaimHandle::new(
            self.gate.clone(),
            child.clone(),
            previous,
            previous_work_state,
            claim_nonce,
        )))
    }

    async fn apply_compaction(
        &self,
        id: &ThreadId,
        change: &CompactionChange,
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().apply_compaction(id, change))
            .await
    }

    async fn apply_message_projections(
        &self,
        id: &ThreadId,
        updates: &[(MessageId, MessageFlags)],
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || {
                self.gate.data().apply_message_projections(id, updates)
            })
            .await
    }

    async fn rewind_history(
        &self,
        id: &ThreadId,
        boundary: RewindBoundary,
        clear_excluded: &[MessageId],
    ) -> SessionResourceResult<RewindOutcome> {
        self.gate
            .with_mutation(id, || {
                self.gate
                    .data()
                    .rewind_history(id, boundary, clear_excluded)
            })
            .await
    }

    async fn remove_history_entries(
        &self,
        id: &ThreadId,
        ids: &[MessageId],
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().remove_history_entries(id, ids))
            .await
    }

    async fn update_session_meta(
        &self,
        id: &ThreadId,
        patch: &SessionMetaPatch,
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().update_meta(id, patch))
            .await
    }

    async fn set_title_if_absent(&self, id: &ThreadId, title: &str) -> SessionResourceResult<bool> {
        self.gate
            .with_mutation(id, || self.gate.data().set_title_if_absent(id, title))
            .await
    }

    async fn replace_title_if_equal(
        &self,
        id: &ThreadId,
        expected: &str,
        title: &str,
    ) -> SessionResourceResult<bool> {
        self.gate
            .with_mutation(id, || {
                self.gate.data().replace_title_if_equal(id, expected, title)
            })
            .await
    }

    async fn set_work_state(&self, id: &ThreadId, state: WorkState) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().set_work_state(id, state))
            .await
    }

    async fn settle_work_state_after_turn(&self, id: &ThreadId) -> SessionResourceResult<bool> {
        self.gate
            .with_mutation(id, || self.gate.data().settle_work_state_after_turn(id))
            .await
    }
    async fn set_context_usage(
        &self,
        id: &ThreadId,
        tokens: Option<u64>,
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(id, || self.gate.data().set_context_usage(id, tokens))
            .await
    }
    async fn delete_session_tree(&self, id: &ThreadId) -> SessionResourceResult<()> {
        // root 在删除前解析：删除整棵树后无法再从存储确认归属。
        let root = self.gate.data().session_root(id).await?;
        // 子树身份与目录也必须在删除前取得：删除后既不知道哪些认领世代随行消失，
        // 也不知道本进程缓存了哪些工作目录。没有认领登记且本组合不缓存观测时跳过读取；
        // 读取失败只放弃回收，不影响删除本身。
        let reclaim_observations = self.gate.local().retains_workspace_observations();
        let tree = if self.gate.has_claims() || reclaim_observations {
            match self.gate.data().list_session_tree(id).await {
                Ok(tree) => Some(tree),
                Err(error) => {
                    tracing::warn!(%error, %id, "session tree cache cleanup skipped");
                    None
                }
            }
        } else {
            None
        };
        let claim_targets: Vec<ThreadId> = tree
            .as_ref()
            .map(|tree| tree.iter().map(|meta| meta.id.clone()).collect())
            .unwrap_or_default();
        let observed_cwds: Vec<std::path::PathBuf> = if reclaim_observations {
            tree.as_ref()
                .map(|tree| {
                    tree.iter()
                        .map(|meta| std::path::Path::new(&meta.cwd).to_path_buf())
                        .collect()
                })
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let result = self
            .gate
            .with_mutation(id, || self.gate.data().delete_tree(id))
            .await;
        if result.is_ok() {
            self.gate.release_claims(&claim_targets);
            if root == *id {
                self.gate.release_pending_for(&root);
            }
            self.gate
                .local()
                .forget_workspace_observations(&observed_cwds);
        }
        result
    }
    async fn recover_session_persistence(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<PersistenceRecovery> {
        self.gate.recover(id).await
    }

    async fn drain_persistence(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.gate.drain(id).await
    }

    async fn mq_enqueue(
        &self,
        thread_id: &ThreadId,
        input: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome> {
        self.gate
            .with_mutation(thread_id, || self.gate.data().mq_enqueue(thread_id, input))
            .await
    }

    async fn mq_query(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<MqEntry>> {
        // 只读投影：不经过 mutation 门禁，也不建立写屏障。
        self.gate.data().mq_query(thread_id, filter).await
    }

    async fn mq_headers(
        &self,
        thread_id: &ThreadId,
        filter: MqFilter,
    ) -> SessionResourceResult<Vec<peri_acp_types::session::MqHeader>> {
        self.gate.data().mq_headers(thread_id, filter).await
    }

    async fn mq_count(&self, thread_id: &ThreadId) -> SessionResourceResult<usize> {
        self.gate.data().mq_count(thread_id).await
    }

    async fn mq_exists(&self, thread_id: &ThreadId) -> SessionResourceResult<bool> {
        self.gate.data().mq_exists(thread_id).await
    }

    async fn mq_watermark(
        &self,
        thread_id: &ThreadId,
    ) -> SessionResourceResult<Option<peri_acp_types::session::MqWatermark>> {
        self.gate.data().mq_watermark(thread_id).await
    }

    async fn mq_cancel(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<MqCancelOutcome> {
        self.gate
            .with_mutation(thread_id, || self.gate.data().mq_cancel(thread_id, id))
            .await
    }

    async fn mq_receive(
        &self,
        thread_id: &ThreadId,
        selection: MqReceiveSelection,
    ) -> SessionResourceResult<MqReceiveOutcome> {
        self.gate
            .with_mutation(thread_id, || {
                self.gate.data().mq_receive(thread_id, selection)
            })
            .await
    }

    async fn mq_clear(&self, thread_id: &ThreadId) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(thread_id, || self.gate.data().mq_clear(thread_id))
            .await
    }

    async fn mq_history_contains(
        &self,
        thread_id: &ThreadId,
        id: MessageId,
    ) -> SessionResourceResult<bool> {
        // 只读事实查询：不经过 mutation 门禁，也不建立写屏障。
        self.gate.data().mq_history_contains(thread_id, id).await
    }

    /// 终态与结果接纳一次提交：门禁按 child 的树根进入，`target` 必须同属该树。
    async fn finalize_child_terminal(
        &self,
        child: &ThreadId,
        status: AgentStatus,
        work_state: WorkState,
        target: &ThreadId,
        message: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome> {
        self.gate
            .with_mutation(child, || {
                self.gate
                    .data()
                    .finalize_child_terminal(child, status, work_state, target, message)
            })
            .await
    }

    /// 无结果终态与门禁同一条树根：事务边界在数据端口，门面只负责排空与互斥。
    async fn settle_terminal_without_result(
        &self,
        child: &ThreadId,
        status: AgentStatus,
        work_state: WorkState,
    ) -> SessionResourceResult<TerminalSettlementOutcome> {
        self.gate
            .with_mutation(child, || {
                self.gate
                    .data()
                    .settle_terminal_without_result(child, status, work_state)
            })
            .await
    }

    async fn settle_retained_mq(
        &self,
        thread_id: &ThreadId,
        reminders: &[peri_acp_types::session::RetainedReminder],
        rows: &[MqEntry],
    ) -> SessionResourceResult<()> {
        self.gate
            .with_mutation(thread_id, || {
                self.gate
                    .data()
                    .settle_retained_mq(thread_id, reminders, rows)
            })
            .await
    }
}

impl Debug for SessionResourcesImpl {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("SessionResourcesImpl")
            .field("home", &self.home)
            .field("lifecycle", &self.lifecycle.state())
            .finish_non_exhaustive()
    }
}
