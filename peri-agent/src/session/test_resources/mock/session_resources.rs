//! `SessionResources` 门面替身：实现契约语义，未覆盖的行为按 `Unsupported` 拒绝而不是静默 no-op。

use crate::session::test_resources::mock::MockResumeClaim;
use crate::session::test_resources::mock::MockSessionResources;
use async_trait::async_trait;

use super::mock_session_resources::MqEnqueueUncertainty;
use peri_acp_types::messages::BaseMessage;
use peri_acp_types::messages::MessageId;
use peri_acp_types::session::{MqEnqueueOutcome, MqInput, ThreadMqStore as _};
use peri_acp_types::session_resources::AccessMode;
use peri_acp_types::session_resources::BindingRecheck;
use peri_acp_types::session_resources::BindingState;
use peri_acp_types::session_resources::ChildResumeClaim;
use peri_acp_types::session_resources::ChildSnapshot;
use peri_acp_types::session_resources::DataCapabilities;
use peri_acp_types::session_resources::ForkSnapshot;
use peri_acp_types::session_resources::FrozenSnapshotBytes;
use peri_acp_types::session_resources::FrozenState;
use peri_acp_types::session_resources::NewSession;
use peri_acp_types::session_resources::PersistenceRecovery;
use peri_acp_types::session_resources::RewindBoundary;
use peri_acp_types::session_resources::RewindOutcome;
use peri_acp_types::session_resources::SessionAvailability;
use peri_acp_types::session_resources::SessionMetaPatch;
use peri_acp_types::session_resources::SessionResourceError;
use peri_acp_types::session_resources::SessionResourceErrorKind;
use peri_acp_types::session_resources::SessionResourceResult;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::session_resources::SessionSnapshot;
use peri_acp_types::session_resources::TerminalSettlementOutcome;
use peri_acp_types::store::CompactionChange;
use peri_acp_types::store::MessageFlags;
use peri_acp_types::store::PersistedPayload;
use peri_acp_types::thread::AgentStatus;
use peri_acp_types::thread::ThreadId;
use peri_acp_types::thread::ThreadMeta;
use peri_acp_types::thread::WorkState;
use peri_acp_types::workspace::ResolvedWorkspace;
use peri_acp_types::workspace::ScopedThreadPage;
use peri_acp_types::workspace::ScopedThreadQuery;
use peri_acp_types::workspace::WorkspaceError;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use std::sync::Arc;

/// 替身的工作区投影：按保存路径造一个自洽的 `ResolvedWorkspace`。
///
/// 替身不建模发现与登记，只保证「路径即目录、目录即根」这一条自洽关系；真实门面
/// 才做发现、登记与复核。
fn doubled_workspace(cwd: &str) -> ResolvedWorkspace {
    let cwd = std::path::PathBuf::from(cwd);
    let workspace_id = peri_acp_types::workspace::WorkspaceId::new();
    ResolvedWorkspace {
        project_id: peri_acp_types::workspace::ProjectId::new(),
        workspace_id,
        cwd: cwd.clone(),
        root: cwd,
        relative_cwd: std::path::PathBuf::new(),
        discovery_snapshot: None,
    }
}

fn unsupported(behavior: &str) -> SessionResourceError {
    SessionResourceError::new(SessionResourceErrorKind::Internal {
        detail: format!("{behavior} is not implemented by the in-memory test double"),
    })
}

#[async_trait]
impl SessionResources for MockSessionResources {
    async fn read_archive_metadata(
        &self,
        _session: &ThreadId,
        _query: &peri_acp_types::context_archive::ArchiveMetadataQuery,
    ) -> SessionResourceResult<peri_acp_types::context_archive::ArchiveMetadataPage> {
        let gate = self
            .archive_probe_gate
            .lock()
            .expect("self archive probe gate mutex must remain unpoisoned throughout the test")
            .take();
        if let Some(gate) = gate {
            gate.wait().await;
            return Err(unsupported("injected archive probe failure"));
        }
        Err(SessionResourceError::new(
            SessionResourceErrorKind::Unsupported,
        ))
    }

    async fn inspect_availability(
        &self,
        _session: Option<&ThreadId>,
    ) -> SessionResourceResult<SessionAvailability> {
        Ok(SessionAvailability {
            access: AccessMode::ReadWrite,
            execution: Some(peri_acp_types::session_resources::ExecutionAvailability::Available),
            capabilities: if self.history_read_only.load(Ordering::SeqCst) {
                DataCapabilities::HistoryReadOnly
            } else {
                DataCapabilities::Complete
            },
        })
    }

    async fn resolve_workspace(
        &self,
        _cwd: &std::path::Path,
    ) -> SessionResourceResult<ResolvedWorkspace> {
        Err(unsupported("resolve_workspace"))
    }

    async fn validate_session(
        &self,
        _id: &ThreadId,
        _workspace: &ResolvedWorkspace,
    ) -> SessionResourceResult<()> {
        Ok(())
    }

    async fn finish_close(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        self.closing
            .lock()
            .expect("self closing mutex must remain unpoisoned throughout the test")
            .remove(id);
        Ok(())
    }

    async fn close_settlement(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<peri_acp_types::session_resources::CloseSettlement> {
        Ok(
            if self
                .closing
                .lock()
                .expect("self closing mutex must remain unpoisoned throughout the test")
                .contains(id)
            {
                peri_acp_types::session_resources::CloseSettlement::Pending
            } else {
                peri_acp_types::session_resources::CloseSettlement::Finished
            },
        )
    }

    async fn create_session(&self, _input: &NewSession) -> SessionResourceResult<()> {
        Err(unsupported("create_session"))
    }

    async fn abandon_initialization(&self, _id: &ThreadId) -> SessionResourceResult<()> {
        Err(unsupported("abandon_initialization"))
    }

    async fn begin_initialization(
        &self,
        _draft: &peri_acp_types::session_resources::NewSessionDraft,
    ) -> SessionResourceResult<Arc<dyn peri_acp_types::session_resources::SessionInitialization>>
    {
        Err(unsupported("begin_initialization"))
    }

    async fn discard_incomplete_initialization(&self, _id: &ThreadId) -> SessionResourceResult<()> {
        Err(unsupported("discard_incomplete_initialization"))
    }

    async fn adopt_legacy_session(
        &self,
        _id: &ThreadId,
        _saved_cwd: &str,
        _workspace: &ResolvedWorkspace,
        _frozen: &peri_acp_types::session_resources::FrozenSnapshotBytes,
    ) -> SessionResourceResult<()> {
        Err(unsupported("adopt_legacy_session"))
    }

    async fn load_session_snapshot(&self, id: &ThreadId) -> SessionResourceResult<SessionSnapshot> {
        // 阶段门按「一次快照读取内部的读序」排布：先行读、继承区、flags。
        if self.claimed.load(Ordering::SeqCst) {
            Self::wait_gate(&self.load_gate).await;
            Self::wait_gate(&self.inherited_load_gate).await;
            Self::wait_gate(&self.flags_load_gate).await;
        }
        let read = self.snapshot_reads.fetch_add(1, Ordering::SeqCst) + 1;
        let fail_at = self.fail_snapshot_at.load(Ordering::SeqCst);
        if fail_at != 0 && read == fail_at {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Internal {
                    detail: "failed to load messages".to_owned(),
                },
            ));
        }
        let Some(region) = self.region(id) else {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::NotFound,
            ));
        };
        Ok(SessionSnapshot {
            meta: region
                .meta
                .unwrap_or_else(|| crate::session::test_resources::mock::default_meta_for(id)),
            binding: match region.binding {
                Some(binding) => BindingState::Bound(binding),
                None => BindingState::Missing,
            },
            frozen: match region.frozen {
                Some(bytes) => FrozenState::Present(FrozenSnapshotBytes::new(bytes)),
                None => FrozenState::LegacyAbsent,
            },
            payloads: region.payloads,
            flags: region.flags,
            inherited: region.inherited,
        })
    }

    async fn load_frozen_state(&self, id: &ThreadId) -> SessionResourceResult<FrozenState> {
        let regions = self
            .regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test");
        let region = regions
            .get(id)
            .ok_or_else(|| SessionResourceError::new(SessionResourceErrorKind::NotFound))?;
        Ok(match &region.frozen {
            Some(bytes) => FrozenState::Present(FrozenSnapshotBytes::new(bytes.clone())),
            None => FrozenState::LegacyAbsent,
        })
    }

    async fn load_session_binding(&self, id: &ThreadId) -> SessionResourceResult<BindingState> {
        // 与生产门面同口径：绑定只来自记录的 binding 区；无 binding 但有父会话
        // 的 region 归为外部/未注册，其余未登记会话仍按真实语义报 `NotFound`。
        // 直接读区数据，不经过 `region()`：预检契约不含历史，不能在这里克隆 payload。
        let regions = self
            .regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test");
        let Some(region) = regions.get(id) else {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::NotFound,
            ));
        };
        Ok(match region.binding.as_ref() {
            Some(binding) => BindingState::Bound(binding.clone()),
            None if region
                .meta
                .as_ref()
                .is_some_and(|meta| meta.parent_thread_id.is_some()) =>
            {
                BindingState::ExternalOrUnregistered
            }
            None => BindingState::Missing,
        })
    }

    async fn validate_bound_workspace(
        &self,
        id: &ThreadId,
        _check: BindingRecheck,
    ) -> SessionResourceResult<ResolvedWorkspace> {
        match self.region(id).and_then(|region| region.meta) {
            Some(meta) => Ok(doubled_workspace(&meta.cwd)),
            None => Err(SessionResourceError::new(
                SessionResourceErrorKind::Workspace(WorkspaceError::BindingMissing),
            )),
        }
    }

    async fn load_session_history(
        &self,
        id: &ThreadId,
    ) -> SessionResourceResult<Vec<PersistedPayload>> {
        // 夹具历史不入库：已登记会话如实回答空历史，未登记报 `NotFound`。
        match self.region(id).and_then(|region| region.meta) {
            Some(_) => Ok(Vec::new()),
            None => Err(SessionResourceError::new(
                SessionResourceErrorKind::NotFound,
            )),
        }
    }

    async fn load_session_meta(&self, id: &ThreadId) -> SessionResourceResult<ThreadMeta> {
        self.regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test")
            .get(id)
            .and_then(|region| region.meta.clone())
            .ok_or_else(|| SessionResourceError::new(SessionResourceErrorKind::NotFound))
    }

    async fn list_sessions(
        &self,
        _query: &ScopedThreadQuery,
    ) -> SessionResourceResult<ScopedThreadPage> {
        Err(unsupported("list_sessions"))
    }

    async fn list_children(&self, parent: &ThreadId) -> SessionResourceResult<Vec<ThreadMeta>> {
        Ok(self
            .threads()
            .into_iter()
            .filter(|meta| meta.parent_thread_id.as_deref() == Some(parent.as_str()))
            .collect())
    }

    async fn list_session_tree(&self, _root: &ThreadId) -> SessionResourceResult<Vec<ThreadMeta>> {
        Ok(Vec::new())
    }

    async fn append_history(
        &self,
        id: &ThreadId,
        payloads: &[PersistedPayload],
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        if !self.writable {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::ReadOnlyStore,
            ));
        }
        let gate = self
            .append_gate
            .lock()
            .expect("self append gate mutex must remain unpoisoned throughout the test")
            .take();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        self.injection
            .lock()
            .expect("self injection mutex must remain unpoisoned throughout the test")
            .append_calls += 1;
        for payload in payloads {
            self.with_region(id, |region| region.payloads.push(payload.clone()));
        }
        Ok(())
    }

    async fn mq_enqueue(
        &self,
        thread_id: &ThreadId,
        input: peri_acp_types::session::MqInput,
    ) -> SessionResourceResult<peri_acp_types::session::MqEnqueueOutcome> {
        self.ensure_writable()?;
        if self.mq_enqueue_failure.load(Ordering::SeqCst) {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Internal {
                    detail: "injected MQ enqueue failure".to_owned(),
                },
            ));
        }
        let gate = self
            .mq_enqueue_gate
            .lock()
            .expect("mq enqueue gate mutex must remain unpoisoned")
            .take();
        if let Some(gate) = gate {
            // 模拟远端：请求已受理，提交由独立任务完成，调用方取消不撤销这次写。
            let mq = self.mq.clone();
            let thread = thread_id.clone();
            let input = input.clone();
            return tokio::spawn(async move {
                gate.wait().await;
                mq.mq_enqueue(&thread, input).await
            })
            .await
            .map_err(|error| {
                SessionResourceError::new(SessionResourceErrorKind::Internal {
                    detail: format!("detached mq enqueue task failed: {error}"),
                })
            })?;
        }
        // 历史优先：已移交的 ID 不再回到 MQ（与真实 adapter 的判定顺序一致）。
        let handed_off = self
            .regions
            .lock()
            .expect("self regions mutex must remain unpoisoned throughout the test")
            .get(thread_id)
            .is_some_and(|region| {
                region
                    .payloads
                    .iter()
                    .any(|payload| payload.id() == input.id)
            });
        if handed_off {
            let mut clock = self
                .mq_clock
                .lock()
                .expect("self mq clock mutex must remain unpoisoned throughout the test");
            *clock += 1;
            let enqueued_at = format!("1970-01-01T00:00:00.{:06}Z", *clock);
            return Ok(peri_acp_types::session::MqEnqueueOutcome {
                disposition: peri_acp_types::session::MqEnqueueDisposition::AlreadyHandedOff,
                entry: peri_acp_types::session::MqEntry {
                    id: input.id,
                    enqueued_at,
                    kind: input.kind,
                    source: input.source,
                    payload: input.payload,
                    policy: input.policy,
                    original_draft: input.original_draft,
                    plugin_selections: input.plugin_selections,
                },
            });
        }
        let fault = {
            let mut fault = self.mq_enqueue_uncertainty.lock().expect(
                "self mq enqueue uncertainty mutex must remain unpoisoned throughout the test",
            );
            match fault.as_mut() {
                Some(pending) if pending.skip == 0 => fault.take(),
                Some(pending) => {
                    pending.skip -= 1;
                    None
                }
                None => None,
            }
        };
        if let Some(fault) = fault {
            return match fault.uncertainty {
                MqEnqueueUncertainty::WithoutWrite => Err(
                    SessionResourceError::persistence_uncertain(Some(thread_id.clone())),
                ),
                MqEnqueueUncertainty::AfterWrite => {
                    self.mq.mq_enqueue(thread_id, input).await?;
                    Err(SessionResourceError::persistence_uncertain(Some(
                        thread_id.clone(),
                    )))
                }
            };
        }
        self.mq.mq_enqueue(thread_id, input).await
    }

    async fn mq_query(
        &self,
        thread_id: &ThreadId,
        filter: peri_acp_types::session::MqFilter,
    ) -> SessionResourceResult<Vec<peri_acp_types::session::MqEntry>> {
        if self
            .mq_query_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Internal {
                    detail: "injected MQ query failure".to_owned(),
                },
            ));
        }
        self.mq.mq_query(thread_id, filter).await
    }

    async fn mq_cancel(
        &self,
        thread_id: &ThreadId,
        id: peri_acp_types::messages::MessageId,
    ) -> SessionResourceResult<peri_acp_types::session::MqCancelOutcome> {
        self.ensure_writable()?;
        self.mq_cancel_ids
            .lock()
            .expect("self mq cancel ids mutex must remain unpoisoned throughout the test")
            .push(id);
        if self
            .mq_cancel_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                remaining.checked_sub(1)
            })
            .is_ok()
        {
            // 提交结果未知：撤回方必须重查/重试，不能把一次 Err 当作未删除。
            return Err(SessionResourceError::persistence_uncertain(Some(
                thread_id.clone(),
            )));
        }
        let gate = self
            .mq_cancel_gate
            .lock()
            .expect("mq cancel gate mutex must remain unpoisoned")
            .take();
        if let Some(gate) = gate {
            gate.wait().await;
        }
        self.mq.mq_cancel(thread_id, id).await
    }

    async fn mq_receive(
        &self,
        thread_id: &ThreadId,
        selection: peri_acp_types::session::MqReceiveSelection,
    ) -> SessionResourceResult<peri_acp_types::session::MqReceiveOutcome> {
        self.ensure_writable()?;
        let outcome = self.mq.mq_receive(thread_id, selection).await?;
        for item in &outcome.items {
            if item.status != peri_acp_types::session::MqReceiveStatus::Committed {
                continue;
            }
            let Some(entry) = item.entry.as_ref() else {
                continue;
            };
            let payload = entry.payload.clone();
            self.with_region(thread_id, |region| {
                if !region
                    .payloads
                    .iter()
                    .any(|known| known.id() == payload.id())
                {
                    region.payloads.push(payload);
                }
            });
        }
        Ok(outcome)
    }

    async fn mq_clear(&self, thread_id: &ThreadId) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        self.mq.mq_clear(thread_id).await
    }

    async fn mq_history_contains(
        &self,
        thread_id: &ThreadId,
        id: peri_acp_types::messages::MessageId,
    ) -> SessionResourceResult<bool> {
        if self.mq_history_failure.load(Ordering::SeqCst) {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Internal {
                    detail: "injected MQ history lookup failure".to_owned(),
                },
            ));
        }
        self.mq.mq_history_contains(thread_id, id).await
    }

    fn install_receive_gate(&self, gate: peri_acp_types::session::ReceiveGate) {
        self.mq.install_receive_gate(gate);
    }

    fn install_query_gate(&self, gate: peri_acp_types::session::ReceiveGate) {
        self.mq.install_query_gate(gate);
    }

    async fn append_reminder_if_absent(
        &self,
        id: &ThreadId,
        message_id: peri_acp_types::messages::MessageId,
        reminder: &peri_acp_types::system_reminder::TrustedSystemReminder,
    ) -> SessionResourceResult<bool> {
        self.ensure_writable()?;
        Self::wait_gate(&self.reminder_append_gate).await;
        self.with_region(id, |region| {
            if let Some(existing) = region
                .payloads
                .iter()
                .find(|payload| payload.id() == message_id)
            {
                if let PersistedPayload::SystemReminder {
                    reminder: stored, ..
                } = existing
                {
                    if stored.as_reminder() == reminder.as_reminder() {
                        return Ok(false);
                    }
                }
                return Err(unsupported("append_reminder_if_absent conflict"));
            }
            region.payloads.push(PersistedPayload::SystemReminder {
                id: message_id,
                reminder: reminder.clone(),
            });
            Ok(true)
        })
    }

    async fn settle_retained_mq(
        &self,
        thread_id: &ThreadId,
        reminders: &[peri_acp_types::session::RetainedReminder],
        rows: &[peri_acp_types::session::MqEntry],
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        // 关闭按水位批量清理全部来源。mq_cancel 只处理用户撤回。
        self.mq
            .mq_receive(thread_id, Self::retained_selection(rows))
            .await?;
        self.with_region(thread_id, |region| {
            for reminder in reminders {
                if !region
                    .payloads
                    .iter()
                    .any(|payload| payload.id() == reminder.id)
                {
                    region.payloads.push(PersistedPayload::SystemReminder {
                        id: reminder.id,
                        reminder: reminder.reminder.clone(),
                    });
                }
            }
        });
        Ok(())
    }

    async fn mark_session_closing(&self, id: &ThreadId) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        self.closing
            .lock()
            .expect("self closing mutex must remain unpoisoned throughout the test")
            .insert(id.clone());
        Ok(())
    }

    async fn is_session_closing(&self, id: &ThreadId) -> SessionResourceResult<bool> {
        Ok(self
            .closing
            .lock()
            .expect("self closing mutex must remain unpoisoned throughout the test")
            .contains(id))
    }

    async fn save_fork(&self, fork: &ForkSnapshot) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        let target = &fork.target;
        self.with_region(&target.thread_id, |region| {
            region.meta = Some(crate::session::test_resources::mock::child_meta(
                &target.thread_id,
                &target.meta,
                false,
            ));
            region.binding = Some(target.binding.clone());
            region.frozen = Some(target.frozen.as_str().to_owned());
            region.payloads = fork.payloads.clone();
            region.flags = fork.flags.clone();
        });
        Ok(())
    }

    async fn save_child(&self, child: &ChildSnapshot) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        let barrier = self
            .child_save_barrier
            .lock()
            .expect("child save barrier mutex must remain unpoisoned")
            .clone();
        if let Some(barrier) = barrier {
            barrier.wait().await;
        }
        let target = &child.target;
        self.ensure_child_parent_snapshot(&child.parent_id, target.frozen.as_str())?;
        // 绑定继承直接父会话，继承区来自调用方。
        self.with_region(&target.thread_id, |region| {
            region.meta = Some(crate::session::test_resources::mock::child_meta(
                &target.thread_id,
                &target.meta,
                true,
            ));
            region.binding = Some(target.binding.clone());
            region.frozen = Some(target.frozen.as_str().to_owned());
            region.inherited = child.inherited.clone();
        });
        Ok(())
    }

    async fn claim_child_resume(
        &self,
        child: &ThreadId,
        _root: &ThreadId,
    ) -> SessionResourceResult<Box<dyn ChildResumeClaim>> {
        self.ensure_writable()?;
        // 与资源实现同构：门禁内「读状态 + 读工作意图 + 写 active」，已有 active 时拒绝并发认领。
        let (previous, previous_work_state) = self
            .region(child)
            .and_then(|region| region.meta)
            .map(|meta| (meta.agent_status, meta.work_state))
            .ok_or_else(|| SessionResourceError::new(SessionResourceErrorKind::NotFound))?;
        if previous.is_active() {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::InvalidInput {
                    detail: "child session is still active".to_owned(),
                },
            ));
        }
        self.write_status(child, AgentStatus::Active);
        let claim_nonce = {
            let mut ledger = self
                .claim_ledger
                .lock()
                .expect("self claim ledger mutex must remain unpoisoned throughout the test");
            ledger.next += 1;
            let nonce = ledger.next;
            ledger.current.insert(child.clone(), nonce);
            nonce
        };
        // 阶段门在写入之后：用例据此断言「已提交的写入不会被调用方 drop 撤销」。
        Self::wait_gate(&self.active_write_gate).await;
        self.claimed.store(true, Ordering::SeqCst);
        Ok(Box::new(MockResumeClaim {
            claimed: Arc::clone(&self.claimed),
            regions: Arc::clone(&self.regions),
            statuses: Arc::clone(&self.statuses),
            status_changed: Arc::clone(&self.status_changed),
            claim_ledger: Arc::clone(&self.claim_ledger),
            claim_nonce,
            child: child.clone(),
            previous,
            previous_work_state,
            settled: AtomicBool::new(false),
        }))
    }

    async fn apply_compaction(
        &self,
        session_id: &ThreadId,
        change: &CompactionChange,
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        let mut injection = self
            .injection
            .lock()
            .expect("self injection mutex must remain unpoisoned throughout the test");
        injection.compaction_calls += 1;
        if injection.uncertain_compaction {
            return Err(SessionResourceError::persistence_uncertain(Some(
                session_id.clone(),
            )));
        }
        if injection.fail_compaction {
            drop(injection);
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Internal {
                    detail: "injected compaction failure".to_owned(),
                },
            ));
        }
        drop(injection);
        self.with_region(session_id, |region| {
            for (id, value) in &change.flag_updates {
                region.flags.insert(*id, value.clone());
            }
            for message in &change.appended_messages {
                region
                    .payloads
                    .push(PersistedPayload::Message(message.clone()));
            }
        });
        if let Some(hook) = self
            .compaction_applied_hook
            .lock()
            .expect("self compaction applied hook mutex must remain unpoisoned throughout the test")
            .take()
        {
            hook();
        }
        Ok(())
    }

    async fn apply_message_projections(
        &self,
        id: &ThreadId,
        updates: &[(MessageId, MessageFlags)],
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        // 全有或全无：单次数据区写入，不产生中途可见的中间态（门面契约的原子性）。
        self.with_region(id, |region| {
            for (target, value) in updates {
                region.flags.insert(*target, value.clone());
            }
        });
        Ok(())
    }

    async fn rewind_history(
        &self,
        id: &ThreadId,
        boundary: RewindBoundary,
        clear_excluded: &[MessageId],
    ) -> SessionResourceResult<RewindOutcome> {
        self.ensure_writable()?;
        self.injection
            .lock()
            .expect("self injection mutex must remain unpoisoned throughout the test")
            .rewind_calls += 1;
        let target = boundary.message_id();
        let Some(region) = self.region(id) else {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::NotFound,
            ));
        };
        let keep = match boundary {
            RewindBoundary::KeepThrough(_) => region
                .payloads
                .iter()
                .position(|payload| payload.id() == target)
                .map(|index| index + 1),
            RewindBoundary::RemoveFrom(_) => region
                .payloads
                .iter()
                .position(|payload| payload.id() == target),
        };
        // 未知边界与真实后端同一语义：不动历史、也不清零，但如实回报「没生效」。
        let Some(len) = keep else {
            return Ok(RewindOutcome::BoundaryMissing);
        };
        let removed: Vec<MessageId> = region.payloads[len..]
            .iter()
            .map(PersistedPayload::id)
            .collect();
        let cleared = clear_excluded.to_vec();
        self.with_region(id, |region| {
            region.payloads.truncate(len);
            for removed_id in &removed {
                region.flags.remove(removed_id);
            }
            let retained: Vec<_> = region
                .payloads
                .iter()
                .map(|payload| {
                    (
                        payload.id(),
                        region.flags.get(&payload.id()).cloned().unwrap_or_default(),
                        matches!(payload.as_message(), Some(BaseMessage::System { .. })),
                    )
                })
                .collect();
            let updates =
                peri_acp_types::store::history::rewind_projection_updates(&retained, &cleared);
            peri_acp_types::store::history::apply_flag_updates(&mut region.flags, &updates);
        });
        Ok(RewindOutcome::Applied)
    }

    async fn remove_history_entries(
        &self,
        id: &ThreadId,
        ids: &[MessageId],
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        self.with_region(id, |region| {
            region
                .payloads
                .retain(|payload| !ids.contains(&payload.id()));
            for removed in ids {
                region.flags.remove(removed);
            }
        });
        Ok(())
    }

    async fn update_session_meta(
        &self,
        id: &ThreadId,
        patch: &SessionMetaPatch,
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        if let Some(status) = patch.status {
            self.write_status(id, status);
        }
        if let Some(config) = &patch.config {
            self.with_region(id, |region| {
                if let Some(meta) = region.meta.as_mut() {
                    meta.config = config.clone();
                }
            });
        }
        Ok(())
    }

    async fn set_work_state(
        &self,
        id: &ThreadId,
        state: peri_acp_types::thread::WorkState,
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        if state == WorkState::Working {
            Self::wait_gate(&self.working_write_gate).await;
            if self.fail_working_write.load(Ordering::SeqCst) {
                return Err(SessionResourceError::new(
                    SessionResourceErrorKind::Unavailable {
                        detail: "injected working write failure".into(),
                    },
                ));
            }
        }
        self.write_work_state(id, state);
        Ok(())
    }

    /// 测试替身的 finalize 故障注入；事务原子性由真实 SQLite／远端用例验证。
    async fn finalize_child_terminal(
        &self,
        child: &ThreadId,
        status: AgentStatus,
        work_state: WorkState,
        target: &ThreadId,
        message: MqInput,
    ) -> SessionResourceResult<MqEnqueueOutcome> {
        self.finalize_attempts.fetch_add(1, Ordering::SeqCst);
        self.finalize_message_ids
            .lock()
            .expect("self finalize message ids mutex must remain unpoisoned throughout the test")
            .push(message.payload.id());
        if self
            .finalize_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Unavailable {
                    detail: "injected finalize failure".into(),
                },
            ));
        }
        if self.finalize_requires_active.load(Ordering::SeqCst) {
            let current = self.load_session_meta(child).await?.agent_status;
            if !current.is_active() {
                return Err(SessionResourceError::new(
                    SessionResourceErrorKind::Conflict {
                        detail: "child terminal settlement requires active child".into(),
                    },
                ));
            }
        }
        self.update_session_meta(
            child,
            &SessionMetaPatch {
                status: Some(status),
                ..Default::default()
            },
        )
        .await?;
        self.set_work_state(child, work_state).await?;
        self.mq_enqueue(target, message).await
    }

    /// 测试替身支持「状态写入前失败」注入，用于验证调用方收敛。
    async fn settle_terminal_without_result(
        &self,
        child: &ThreadId,
        status: AgentStatus,
        work_state: WorkState,
    ) -> SessionResourceResult<TerminalSettlementOutcome> {
        self.ensure_writable()?;
        let current = self.load_session_meta(child).await?.agent_status;
        if current.is_terminal() {
            return Ok(TerminalSettlementOutcome::AlreadyTerminal(current));
        }
        self.set_work_state(child, work_state).await?;
        if self
            .terminal_status_failures
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            return Err(SessionResourceError::new(
                SessionResourceErrorKind::Internal {
                    detail: "injected terminal status failure".into(),
                },
            ));
        }
        self.update_session_meta(
            child,
            &SessionMetaPatch {
                status: Some(status),
                ..Default::default()
            },
        )
        .await?;
        Ok(TerminalSettlementOutcome::Settled)
    }

    async fn set_context_usage(
        &self,
        id: &ThreadId,
        tokens: Option<u64>,
    ) -> SessionResourceResult<()> {
        self.ensure_writable()?;
        self.write_context_usage(id, tokens);
        Ok(())
    }

    async fn delete_session_tree(&self, _id: &ThreadId) -> SessionResourceResult<()> {
        Err(unsupported("delete_session_tree"))
    }

    async fn recover_session_persistence(
        &self,
        _id: &ThreadId,
    ) -> SessionResourceResult<PersistenceRecovery> {
        Ok(PersistenceRecovery::Recovered)
    }

    async fn drain_persistence(&self, _id: &ThreadId) -> SessionResourceResult<()> {
        Ok(())
    }
}
