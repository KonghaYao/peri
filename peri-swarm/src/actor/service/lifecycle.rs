//! Turn lifecycle reconciliation shared by the actor and Mini (#730 / #732).
//!
//! Ownership proof lives with each caller: a settlement is allowed only when the
//! process can show that no live turn owns the rows (a single-process restart, a
//! closed host, or a runtime whose live slot and in-memory turn are both empty).

use super::*;
use crate::domain::TurnStatus;

/// Close every persisted open turn that no live process can own.
///
/// Mini calls this before it starts serving. One process means every `running`
/// row and open turn belongs to a previous host, so the scan is a proof;
/// multi-host deployments must not reuse it. Vault sessions keep their
/// dedicated stop/opening fences and are skipped.
///
/// A free function because the scan is process-wide: it belongs to the keyed
/// directory, not to one session's executor.
pub(crate) async fn settle_ownerless_sessions(
    store: &dyn SwarmStore,
    resources: Option<&dyn SessionResources>,
) -> Result<usize, SwarmError> {
    const PAGE: u32 = 200;
    let mut after: Option<String> = None;
    let mut settled = 0usize;
    loop {
        let rows = store
            .swarm_unsettled_sessions(after.as_deref(), PAGE)
            .await
            .map_err(|error| store_failure("unsettled_sessions", error))?;
        let short = rows.len() < PAGE as usize;
        for row in &rows {
            if is_vault_session(row) {
                tracing::debug!(
                    logical_id = %row.logical_id,
                    "vault session left to its dedicated recovery"
                );
                continue;
            }
            // 已启动 Turn 的工作事实留给 session/resume 判定；扫库不是恢复证明。
            if let Some(resources) = resources {
                let open = store
                    .swarm_open_turn(&row.logical_id)
                    .await
                    .map_err(|error| store_failure("open_turn", error))?;
                if !open.is_some_and(|turn| {
                    matches!(turn.status, TurnStatus::InProgress | TurnStatus::Waiting)
                }) {
                    AcpChild::settle_lost_root(resources, &row.root_session_id)
                        .await
                        .map_err(child_error)?;
                }
            }
            crate::service::settle_ownerless_turns(
                store,
                row,
                crate::service::TurnSettlement::HostExited,
                false,
            )
            .await?;
            settled += 1;
            tracing::info!(
                logical_id = %row.logical_id,
                "settled a turn left open by the previous mini host"
            );
        }
        match rows.last() {
            Some(row) => after = Some(row.logical_id.clone()),
            None => break,
        }
        if short {
            break;
        }
    }
    Ok(settled)
}

impl AcpSwarmService {
    /// Remove the ordinary runtime, so no later input can attach to a host that
    /// is about to be stopped.
    pub(super) async fn take_ordinary_runtimes(&self) -> Vec<Arc<SessionRuntime>> {
        let mut slot = self.slot.lock();
        if let Some(stopping) = self.stopping.lock().take() {
            return vec![stopping];
        }
        let ordinary = slot.as_ref().is_some_and(|runtime| runtime.vault.is_none());
        if !ordinary {
            return Vec::new();
        }
        let taken = slot.take().into_iter().collect();
        drop(slot);
        self.counters.host_stopped();
        taken
    }

    /// Settle a persistent open turn that this process provably cannot be
    /// executing.
    ///
    /// The ownership proof is a live runtime whose turn slot is empty **and**
    /// whose in-memory turn is closed. The session admission is taken first so
    /// the check cannot run between an acceptance's queued reservation and the
    /// in-memory turn that owns it. `turn_terminal` then serializes the check
    /// with a `finish_turn` that has already cleared both but not yet persisted,
    /// so a normally closing turn is never overwritten by the settlement. A
    /// retained terminal from a failed write is persisted first: its real
    /// outcome must win over the synthetic `failed` settlement (#732).
    ///
    /// Returns the number of turn rows closed (0 while a live turn exists).
    pub(super) async fn reconcile_ownerless_turns(
        &self,
        logical_id: &LogicalId,
    ) -> Result<u64, SwarmError> {
        let Some(runtime) = self.slot_for(logical_id) else {
            return Ok(0);
        };
        if runtime.vault.is_some() || runtime.child.recovering() {
            return Ok(0);
        }
        // Serialize with acceptance and `begin_turn`: a just-accepted input has
        // already written its queued reservation and (under this admission)
        // publishes its in-memory turn before releasing the lock. Checking
        // without the lock could settle that reservation as failed and a later
        // `begin_turn` would flip it back to in_progress, exposing a
        // `failed → in_progress` sequence to pollers.
        let _admission = runtime.gate.admission().lock().await;
        if runtime.is_running() || runtime.log.has_open_turn() {
            return Ok(0);
        }
        let _terminal = runtime.log.lock_terminal().await;
        if runtime.is_running() || runtime.log.has_open_turn() {
            return Ok(0);
        }
        // A terminal kept after its bounded retries failed explains the open
        // row; write it instead of replacing the real outcome with `failed`.
        runtime.log.retry_pending_terminal_locked().await?;
        runtime.log.rehydrate_open_turn_locked().await?;
        if runtime.log.has_open_turn() {
            return Ok(0);
        }
        let Some(row) = self
            .store
            .swarm_get_session(logical_id.as_str())
            .await
            .map_err(|error| store_failure("get_session", error))?
        else {
            return Ok(0);
        };
        let open = self
            .store
            .swarm_has_open_turn(logical_id.as_str())
            .await
            .map_err(|error| store_failure("has_open_turn", error))?;
        if !open && row.state != SessionState::Running {
            return Ok(0);
        }
        let closed = crate::service::settle_ownerless_turns(
            self.store.as_ref(),
            &row,
            crate::service::TurnSettlement::HostExited,
            false,
        )
        .await?;
        runtime.log.rehydrate_open_turn_locked().await?;
        Ok(closed)
    }
}
