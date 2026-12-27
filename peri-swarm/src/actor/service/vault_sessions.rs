//! Session owner 的专用宿主装配；没有普通桥或普通 ACP 声明的回退。

use std::path::PathBuf;
use std::sync::Arc;

use super::activity::ActivityKind;
use super::{
    store_failure, AcpSwarmService, ChildSpec, ItemLog, LogicalId, SessionRuntime, SwarmError,
    SwarmSessionPatch, SwarmSessionRow,
};
use crate::actor::vault_host::VaultHostOpening;
use crate::actor::vault_mount::{
    is_vault_session, runtime_unavailable, stop_unconfirmed, VaultHold, VaultHostEntry, VaultMounts,
};
use crate::domain::SessionState;
use crate::vaults::session::{session_error, VaultIds};
use crate::vaults::VaultError;

impl AcpSwarmService {
    pub(super) fn vaults(&self) -> VaultMounts<'_> {
        VaultMounts::new(self.store.as_ref(), &self.config.vaults)
    }

    pub(super) fn check_vault_admission(&self) -> Result<(), SwarmError> {
        self.config.vaults.check_admission()
    }

    /// 只有新协议的 VaultCreating 行可在没有本实例宿主记录时进入装配。
    pub(super) async fn require_vault_owner(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<(), SwarmError> {
        use SessionState::*;
        if !is_vault_session(row) {
            return Ok(());
        }
        self.check_vault_admission()?;
        self.vaults().require_enabled()?;
        if row.state == VaultCreating && self.config.vaults.stops.get(&row.logical_id).is_none() {
            return Ok(());
        }
        let stops = &self.config.vaults.stops;
        if stops.owns(&row.logical_id, &row.root_session_id) {
            return if matches!(row.state, Idle | Running | Recovering | Failed)
                && stops.get(&row.logical_id).is_none()
            {
                Ok(())
            } else {
                Err(stop_unconfirmed())
            };
        }
        self.latch_vault_stop(row).await?;
        Err(stop_unconfirmed())
    }

    pub(in crate::actor) async fn latch_vault_stop(
        &self,
        row: &SwarmSessionRow,
    ) -> Result<bool, SwarmError> {
        use SessionState::*;
        let from = [
            Creating,
            Idle,
            Running,
            Recovering,
            Failed,
            VaultOpening,
            VaultMutating,
        ];
        self.vaults()
            .store()?
            .transition_vault_state(row, &from, VaultStopUnconfirmed)
            .await
            .map_err(session_error)
    }

    pub(super) async fn move_vault_state(
        &self,
        row: &SwarmSessionRow,
        from: SessionState,
        to: SessionState,
    ) -> Result<(), SwarmError> {
        if self
            .vaults()
            .store()?
            .transition_vault_state(row, &[from], to)
            .await
            .map_err(|error| match error {
                VaultError::Conflict if to == SessionState::VaultMutating => SwarmError::new(
                    crate::domain::ErrorKind::Unavailable,
                    crate::domain::ErrorCode::VaultRuntimeUnavailable,
                    "the Vault session is busy, retry the operation shortly",
                )
                .with_source(error),
                other => session_error(other),
            })?
        {
            return Ok(());
        }
        Err(stop_unconfirmed())
    }

    pub(super) async fn ensure_vault_live(
        &self,
        row: &SwarmSessionRow,
        current: Option<&Arc<SessionRuntime>>,
        logical_id: &LogicalId,
    ) -> Result<bool, SwarmError> {
        self.require_vault_owner(row).await?;
        if let Some(runtime) = current {
            let _admission = runtime.gate.admission().lock().await;
            if runtime
                .vault
                .as_ref()
                .ok_or_else(stop_unconfirmed)?
                .is_ready()
                .await?
                && !self.can_refresh_artifacts(runtime, logical_id).await
            {
                return Ok(true);
            }
            if super::mutation_blocked(runtime, logical_id).is_some() {
                return Err(runtime_unavailable());
            }
            self.move_vault_state(row, row.state, SessionState::VaultMutating)
                .await?;
            self.stop_vault_session(row, Some(runtime), false).await?;
            self.move_vault_state(row, SessionState::VaultMutating, row.state)
                .await?;
        } else if row.state != SessionState::VaultCreating
            && !self
                .config
                .vaults
                .stops
                .is_confirmed(&row.logical_id, &row.root_session_id)
        {
            self.latch_vault_stop(row).await?;
            return Err(stop_unconfirmed());
        }
        let interrupted =
            crate::service::persisted_turn_resume_required(self.store.as_ref(), row).await?;
        let model = self.resolve_model(row.model.as_deref())?;
        let entry = if matches!(
            row.state,
            SessionState::VaultCreating | SessionState::Failed
        ) {
            VaultHostEntry::RecoverCreating
        } else {
            VaultHostEntry::Load
        };
        let (runtime, opening) = self
            .spawn_vault_runtime(row, model, entry, interrupted)
            .await?;
        self.publish_vault_runtime(row, runtime, opening).await?;
        Ok(true)
    }

    pub(super) async fn publish_vault_runtime(
        &self,
        row: &SwarmSessionRow,
        runtime: Arc<SessionRuntime>,
        opening: VaultHostOpening,
    ) -> Result<(), SwarmError> {
        let publish = async {
            self.check_vault_admission()?;
            self.move_vault_state(row, SessionState::VaultOpening, SessionState::Idle)
                .await?;
            self.check_vault_admission()
        }
        .await;
        if let Err(error) = publish {
            drop(opening);
            let latched = self.latch_vault_stop(row).await;
            // 即使状态库失败，本实例也要尝试用保留的句柄停掉两侧。
            let stopped = self.stop_vault_session(row, None, false).await;
            latched?;
            stopped?;
            return Err(error);
        }
        self.publish_runtime(runtime);
        opening.publish();
        Ok(())
    }

    pub(super) async fn spawn_vault_runtime(
        &self,
        row: &SwarmSessionRow,
        model: Option<String>,
        entry: VaultHostEntry,
        interrupted: bool,
    ) -> Result<(Arc<SessionRuntime>, VaultHostOpening), SwarmError> {
        if self.config.vaults.stops.get(&row.logical_id).is_some() {
            return Err(stop_unconfirmed());
        }
        let hub = self.hub_for(&row.logical_id);
        let log = Arc::new(ItemLog::new(
            &row.logical_id,
            Arc::clone(&self.store),
            hub.sender(),
            hub.tail(),
        ));
        let logical_id = LogicalId::parse(&row.logical_id)?;
        let config = self.child_config(ChildSpec {
            logical_id: &logical_id,
            cwd: PathBuf::from(&row.cwd),
            model,
            instructions: row.instructions.clone(),
            mcp_tools: Vec::new(),
            workspace: None,
            root_session_id: row.root_session_id.clone(),
        });
        let artifact_expires_at = config
            .artifacts_mcp
            .as_ref()
            .map(|binding| binding.token.expires_at());
        let vaults = self.vaults();
        let (live, opening) = match vaults.start(row).await {
            Ok(opened) => opened,
            Err(error) => {
                if self.config.vaults.stops.get(&row.logical_id).is_some() {
                    if error.code() != crate::domain::ErrorCode::VaultSandboxStartFailed {
                        // 迟到提交隔离（Stopped）不在错误锁存的来源状态中。
                        self.latch_vault_stop(row).await?;
                        return Err(stop_unconfirmed());
                    }
                    self.stop_vault_session(row, None, false).await?;
                    self.move_vault_state(row, SessionState::VaultOpening, row.state)
                        .await?;
                }
                return Err(error);
            }
        };
        // 旧 turn 只结为失败，不能换 run 继续执行；waiting Turn 重建到内存后
        // 才交给宿主层，避免专用宿主在恢复分类前丢失 open Turn 所有权。
        let settled = if interrupted {
            log.settle_interrupted_turn().await
        } else {
            log.rehydrate_open_turn().await
        };
        let result = match settled.and_then(|()| self.check_vault_admission()) {
            Ok(()) => {
                live.open_host(config, log.clone(), entry, &opening.stop.host)
                    .await
            }
            Err(error) => Err(error),
        };
        let error = match result {
            Ok(child) => {
                let child = Arc::new(child);
                opening.stop.host.retain(child.clone());
                if child.session_id() == row.root_session_id {
                    let mut runtime =
                        SessionRuntime::new_counted(child, log, self.counters.clone());
                    runtime.vault = Some(live);
                    runtime.artifact_expires_at = artifact_expires_at;
                    return Ok((Arc::new(runtime), opening));
                }
                runtime_unavailable()
            }
            Err(error) => error,
        };
        let previous =
            if row.state == SessionState::VaultCreating && !opening.stop.host.never_opened() {
                SessionState::Failed
            } else {
                row.state
            };
        drop(opening);
        self.stop_vault_session(row, None, false).await?;
        self.move_vault_state(row, SessionState::VaultOpening, previous)
            .await?;
        Err(error)
    }

    /// 调用方持结构锁（`structure`），且已检查 turn 准入。任何未确认结果都保留原 ACP
    /// owner，并阻止下一次启动。先确认 ACP，避免沙箱服务提前暴露可重装的环境。
    pub(super) async fn stop_vault_session(
        &self,
        row: &SwarmSessionRow,
        runtime: Option<&Arc<SessionRuntime>>,
        close: bool,
    ) -> Result<(), SwarmError> {
        let id = row.logical_id.as_str();
        let stops = &self.config.vaults.stops;
        // 专用创建与变更均先做 CAS；缺原实例宿主证据不准猜测。
        if row.state != SessionState::VaultCreating && !stops.owns(id, &row.root_session_id) {
            return Err(stop_unconfirmed());
        }
        let pending = stops.get(id);
        let without_host = row.state == SessionState::VaultCreating
            && !stops.owns(id, &row.root_session_id)
            || stops.is_confirmed(id, &row.root_session_id)
            || pending
                .as_ref()
                .is_some_and(|attempt| !attempt.is_opening() && attempt.host.never_opened());
        if runtime.is_none()
            && pending
                .as_ref()
                .and_then(|stop| stop.host.child())
                .is_none()
            && !without_host
        {
            self.latch_vault_stop(row).await?;
            return Err(stop_unconfirmed());
        }
        let stop = stops.retain(id, runtime.map(|runtime| runtime.child.clone()));
        let mut closing = stop.attempt.lock().await;
        if stop.is_opening() || (!close && *closing) {
            return Err(stop_unconfirmed());
        }
        *closing |= close;
        if let Some(live) = runtime.and_then(|runtime| runtime.vault.as_ref()) {
            live.mark_lost();
        }
        if let Some(child) = stop.host.child() {
            if !child.shutdown().await.complete {
                self.latch_vault_stop(row).await?;
                return Err(stop_unconfirmed());
            }
        }
        let vaults = self.vaults();
        let result = if *closing {
            vaults.close(row).await
        } else {
            vaults.fence(row).await
        };
        if result.is_err() {
            self.latch_vault_stop(row).await?;
            return Err(stop_unconfirmed());
        }
        self.clear_runtime(id);
        stops.confirmed(id, &row.root_session_id);
        stops.finish(id, &stop);
        Ok(())
    }

    /// 预检先于 fence；CAS 发现预检有变化时重做检查，不在存储锁中等待 bridge。
    pub(super) async fn patch_session_with_vaults(
        &self,
        row: &SwarmSessionRow,
        logical_id: &LogicalId,
        runtime: Option<&Arc<SessionRuntime>>,
        patch: SwarmSessionPatch,
        ids: &VaultIds,
        host_changes: bool,
    ) -> Result<(), SwarmError> {
        let vaults = self.vaults();
        let has_tools = patch
            .mcp_tools
            .as_ref()
            .is_some_and(|tools| !tools.is_empty());
        let candidate = vaults.candidate(row, ids, has_tools).await?;
        let dedicated = is_vault_session(row);
        let fencing = candidate.is_some() || (dedicated && host_changes);
        if dedicated {
            self.check_vault_admission()?;
        }
        if fencing {
            self.move_vault_state(row, row.state, SessionState::VaultMutating)
                .await?;
            self.stop_vault_session(row, runtime, false).await?;
        } else if self.config.vaults.stops.get(logical_id.as_str()).is_some() {
            return Err(stop_unconfirmed());
        }
        if dedicated && self.check_vault_admission().is_err() {
            if fencing {
                self.latch_vault_stop(row).await?;
            }
            return Err(stop_unconfirmed());
        }
        let result = if let Some(candidate) = candidate {
            vaults.patch_after_fence(row, &patch, ids, candidate).await
        } else {
            self.store
                .swarm_patch_session(patch)
                .await
                .map_err(|error| store_failure("patch_session", error))
        };
        if fencing {
            if result
                .as_ref()
                .is_err_and(|err| err.code() == crate::domain::ErrorCode::VaultStorageUnavailable)
            {
                // 未知 COMMIT 保持锁存，避免下一次 start 读取尚未确定的代。
                self.latch_vault_stop(row).await?;
                return Err(stop_unconfirmed());
            }
            self.move_vault_state(row, SessionState::VaultMutating, row.state)
                .await?;
        }
        result
    }

    pub(super) async fn close_vault_session(
        &self,
        row: &SwarmSessionRow,
        runtime: Option<&Arc<SessionRuntime>>,
    ) -> Result<(), SwarmError> {
        // The fence and the mount delete are durable writes owned by this
        // generation; retirement must see them as activity.
        let _activity = self.activity.acquire(ActivityKind::StopWrite);
        self.check_vault_admission()?;
        self.move_vault_state(row, row.state, SessionState::VaultMutating)
            .await?;
        self.stop_vault_session(row, runtime, true).await?;
        if self
            .vaults()
            .store()?
            .delete_mounted_session(row)
            .await
            .is_err()
        {
            self.latch_vault_stop(row).await?;
            return Err(stop_unconfirmed());
        }
        self.config.vaults.stops.forget(&row.logical_id);
        Ok(())
    }

    pub(super) async fn shutdown_vault_hosts(&self) -> Vec<super::ChildShutdown> {
        let _activity = self.activity.acquire(ActivityKind::StopWrite);
        let _structure = self.structure.lock().await;
        // The ledger can be shared by every Mini key; a stop is owned by the
        // key that owns the host. Retiring admission is the scope owner's job
        // (actor or directory), never one key's shutdown.
        let mut ids: Vec<String> = self
            .config
            .vaults
            .stops
            .session_ids()
            .into_iter()
            .filter(|id| self.serves_vault_key(id))
            .collect();
        ids.extend(
            self.slot
                .lock()
                .iter()
                .filter(|runtime| runtime.vault.is_some())
                .map(|runtime| runtime.log.logical_id().to_owned())
                .filter(|id| self.serves_vault_key(id)),
        );
        ids.sort_unstable();
        ids.dedup();
        let mut reports = Vec::new();
        for id in ids {
            let runtime = self.slot_for_key(&id);
            let _admission = match &runtime {
                Some(runtime) => Some(runtime.gate.admission().lock().await),
                None => None,
            };
            if let Some(live) = runtime.as_ref().and_then(|runtime| runtime.vault.as_ref()) {
                live.mark_lost();
            }
            let child = runtime
                .as_ref()
                .map(|rt| rt.child.clone())
                .or_else(|| self.config.vaults.stops.get(&id)?.host.child());
            if let Some(child) = &child {
                child.close_admission();
            }
            if let Some(runtime) = &runtime {
                let _ = runtime
                    .log
                    .invalidate_approvals(crate::domain::SettlementReason::ActorLost)
                    .await;
            }
            if let Some(child) = child {
                reports.push(child.shutdown().await);
            }
            if let Ok(Some(row)) = self.store.swarm_get_session(&id).await {
                // 退役实例可回收两个资源，但即使先前已确认本地停止，也必须锁存错误态。
                let pending = self.config.vaults.stops.get(&id);
                if runtime.is_none()
                    && pending.is_none()
                    && !self.config.vaults.stops.owns(&id, &row.root_session_id)
                {
                    continue;
                }
                if runtime.is_some() || pending.is_some() {
                    let closing = if let Some(stop) = pending {
                        *stop.attempt.lock().await
                    } else {
                        false
                    };
                    if self
                        .stop_vault_session(&row, runtime.as_ref(), closing)
                        .await
                        .is_err()
                    {
                        tracing::warn!(logical_id = id, "Vault 宿主退役时未确认双侧停止");
                    }
                }
                if self.latch_vault_stop(&row).await.is_err() {
                    tracing::warn!(logical_id = id, "Vault 宿主退役时未记录错误态");
                }
            }
        }
        reports
    }
}

impl SessionRuntime {
    pub(super) fn owns_vault_hold(&self, hold: Option<&VaultHold>) -> bool {
        match (&self.vault, hold) {
            (Some(live), Some(hold)) => hold.belongs_to(live),
            (None, None) => true,
            _ => false,
        }
    }

    pub(super) fn retain_steer_hold(&self, admitted_turn: &str, hold: Arc<VaultHold>) {
        if self.gate.retain_steer_hold(admitted_turn, &hold) {
            return;
        }
        // 等待/无 slot steer 没有 TurnSlot；由 Turn 生命周期持有到对应执行释放，
        // Turn 已替换时立即丢弃以完成回滚。
        let _ = self.log.retain_steer_hold(admitted_turn, hold);
    }

    pub(super) async fn wait_vault_loss(&self) {
        match &self.vault {
            Some(live) => live.wait_lost().await,
            None => std::future::pending().await,
        }
    }
}

pub(super) fn vault_turn_failure() -> (SwarmError, super::TurnOutcome) {
    let error = session_error(VaultError::SnapshotUnavailable);
    let outcome = super::TurnOutcome::Failed {
        code: -32603,
        message: "the dedicated Vault run became unavailable".to_owned(),
    };
    (error, outcome)
}
