//! Turn lifecycle reconciliation shared by the actor and Mini (#730 / #732).
//!
//! Ownership proof lives with each caller: a settlement is allowed only when the
//! process can show that no live turn owns the rows (a single-process restart, a
//! closed host, or a runtime whose live slot and in-memory turn are both empty).

use super::*;

impl AcpSwarmService {
    /// Close every persisted open turn that no live process can own.
    ///
    /// Mini calls this before it starts serving. One process means every
    /// `running` row and open turn belongs to a previous host, so the scan is a
    /// proof; multi-host deployments must not reuse it. Vault sessions keep
    /// their dedicated stop/opening fences and are skipped.
    pub async fn settle_ownerless_sessions(&self) -> Result<usize, SwarmError> {
        const PAGE: u32 = 200;
        let mut after: Option<String> = None;
        let mut settled = 0usize;
        loop {
            let rows = self
                .store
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
                crate::service::settle_ownerless_turns(
                    self.store.as_ref(),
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

    /// Remove every ordinary runtime, so no later input can attach to a host
    /// that is about to be stopped.
    pub(super) async fn take_ordinary_runtimes(&self) -> Vec<Arc<SessionRuntime>> {
        let mut sessions = self.sessions.lock();
        let ordinary: Vec<_> = sessions
            .iter()
            .filter(|(_, rt)| rt.vault.is_none())
            .map(|(id, _)| id.clone())
            .collect();
        ordinary
            .into_iter()
            .filter_map(|id| sessions.remove(&id))
            .collect()
    }
}
