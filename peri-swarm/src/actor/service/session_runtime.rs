//! 一个宿主代次的唯一活跃根会话。
//!
//! [`SessionRuntime`] 持有一个 [`AcpChild`] 及其 [`ItemLog`]；该代次的
//! [`TurnGate`] 负责准入与取消收据，宿主替换会换一个新 runtime，旧代次的
//! 迟到控制无法命中新 turn。

use super::*;
use crate::actor::runtime::ChildError;
use crate::observability::LifecycleCounters;

/// One live root session: child host, item log, turn slot and SSE channel.
pub(crate) struct SessionRuntime {
    pub(super) child: Arc<AcpChild>,
    pub(super) log: Arc<ItemLog>,
    pub(super) vault: Option<VaultLive>,
    pub(super) artifact_expires_at: Option<i64>,
    /// The host's last reported `pendingTasks` snapshot (subagents and other
    /// work that only this host can finish). `0` after a new turn starts; a new
    /// host starts at `0` because it owns no background work yet.
    ///
    /// 高 32 位是快照代次，低 32 位是计数。探测在发起前记录代次，返回时只有代次
    /// 未变才写回；新 turn 的 `0` 或 prompt 回复会递增代次，旧探测因此不能把更晚
    /// 的 `1` 覆盖成 `0`（仅比较计数无法识别 `1 → 0 → 1`）。
    pub(super) pending_background: AtomicU64,
    /// Test-only stand-in for [`Self::vault`]: the real Vault host needs a full
    /// bridge, and retirement routing is what the lib test exercises.
    #[cfg(test)]
    pub(super) vault_marker: bool,
    /// 该宿主代次的控制归属：准入、运行 slot、steer 目标与取消收据。
    /// 宿主替换会换一个新的 gate，旧代次的迟到控制无法命中新 turn。
    pub(super) gate: TurnGate,
    /// 仅供测试观察准入快照已读取；生产路径没有此通知，不改变生产时序。
    #[cfg(test)]
    pub(super) steer_waiting: tokio::sync::Notify,
}

impl SessionRuntime {
    #[cfg(test)]
    pub(super) fn new(child: Arc<AcpChild>, log: Arc<ItemLog>) -> Self {
        Self::assemble(child, log, TurnGate::new())
    }

    /// 装配进程级 turn 计数；宿主替换仍会换一个新的 gate。
    pub(super) fn new_counted(
        child: Arc<AcpChild>,
        log: Arc<ItemLog>,
        counters: LifecycleCounters,
    ) -> Self {
        Self::assemble(child, log, TurnGate::new_counted(counters))
    }

    fn assemble(child: Arc<AcpChild>, log: Arc<ItemLog>, gate: TurnGate) -> Self {
        Self {
            child,
            log,
            vault: None,
            artifact_expires_at: None,
            pending_background: AtomicU64::new(0),
            #[cfg(test)]
            vault_marker: false,
            gate,
            #[cfg(test)]
            steer_waiting: tokio::sync::Notify::new(),
        }
    }

    // ACP headers are fixed at attach. Refresh an idle generation before
    // admitting new work in the last hour, including hosts with no idle TTL.
    pub(super) fn artifact_refresh_due(&self) -> bool {
        self.artifact_expires_at.is_some_and(|expiry| {
            expiry <= crate::domain::official::unix_now().saturating_add(3600)
        })
    }

    pub(super) async fn can_refresh_artifacts(&self, id: &LogicalId) -> bool {
        if !self.artifact_refresh_due()
            || super::mutation_blocked(self, id).is_some()
            || !self.log.required_actions().is_empty()
        {
            return false;
        }
        if self.pending_background() == 0 && !self.child.owns_host().await {
            return true;
        }
        match peri_time::timeout(Duration::from_secs(2), self.refresh_pending_background()).await {
            Ok(Ok(pending)) => pending == 0,
            _ => {
                tracing::warn!(
                    logical_id = id.as_str(),
                    "delaying artifact token renewal until background work is confirmed idle"
                );
                false
            }
        }
    }

    /// Background work reported by the host's last prompt reply.
    pub(super) fn pending_background(&self) -> u32 {
        Self::pending_count(self.pending_background.load(Ordering::SeqCst))
    }

    /// Record the host's `pendingTasks` snapshot; the next turn clears it.
    ///
    /// 递增代次让探测期间已发起的结果失效（见 `pending_background` 字段）。
    pub(super) fn set_pending_background(&self, pending: u32) {
        let mut current = self.pending_background.load(Ordering::SeqCst);
        loop {
            let generation = current >> 32;
            let next = (generation.wrapping_add(1) << 32) | u64::from(pending);
            match self.pending_background.compare_exchange(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    /// Re-read the host's background work and replace the snapshot.
    ///
    /// The prompt reply only says what was unsettled when the turn ended; a
    /// task that finished afterwards must stop blocking retirement. A probe that
    /// overlapped a newer turn must not write back: retirement would otherwise
    /// see an old `0` and shut the host down with unsettled work.
    pub(super) async fn refresh_pending_background(&self) -> Result<u32, ChildError> {
        let observed = self.pending_background.load(Ordering::SeqCst);
        let generation = observed >> 32;
        let pending = self.child.unsettled_background_tasks().await?;
        let mut current = self.pending_background.load(Ordering::SeqCst);
        loop {
            if current >> 32 != generation {
                // 探测期间有新 turn 写入快照；保留更晚的值，丢弃本次结果。
                return Ok(Self::pending_count(current));
            }
            let next = (generation << 32) | u64::from(pending);
            match self.pending_background.compare_exchange(
                current,
                next,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => return Ok(pending),
                Err(actual) => current = actual,
            }
        }
    }

    fn pending_count(packed: u64) -> u32 {
        (packed & u64::from(u32::MAX)) as u32
    }

    /// Whether retirement must take the dedicated Vault proof path.
    pub(super) fn has_vault(&self) -> bool {
        self.vault.is_some() || self.vault_marker_for_test()
    }

    #[cfg(test)]
    pub(super) fn mark_vault_for_test(&mut self) {
        self.vault_marker = true;
    }

    #[cfg(test)]
    fn vault_marker_for_test(&self) -> bool {
        self.vault_marker
    }

    #[cfg(not(test))]
    fn vault_marker_for_test(&self) -> bool {
        false
    }

    pub(super) async fn ready_for_input(&self) -> Result<(), SwarmError> {
        match self.child.wait_for_recovery().await {
            Ok(super::super::runtime::RecoveryWait::Ready) => Ok(()),
            Ok(super::super::runtime::RecoveryWait::Pending) => Err(SwarmError::new(
                ErrorKind::Conflict,
                ErrorCode::TurnInProgress,
                "the recovered session is processing durable work; retry this input after the turn",
            )),
            Ok(super::super::runtime::RecoveryWait::Failed { reason }) => {
                self.log.fail_waiting_recovery(&reason).await.map_err(|error| {
                    tracing::warn!(%error, %reason, "swarm could not fail the waiting turn after recovery retry");
                    error
                })?;
                Err(child_error(super::super::runtime::ChildError::Local(
                    format!("session recovery failed: {reason}"),
                )))
            }
            Err(error) => {
                if let Err(fail_error) = self.log.fail_waiting_recovery("resume_failed").await {
                    tracing::warn!(
                        %fail_error,
                        "swarm could not fail the waiting turn after resume failure"
                    );
                }
                Err(child_error(error))
            }
        }
    }

    pub(super) fn is_running(&self) -> bool {
        self.gate.is_running()
    }
}

/// A history page read back from the ACP host (`_peri/history/read`).
///
/// Paging is read-only and never becomes `swarm_items`; `swarm_items` stays the
/// single replayable record (`design §6.1`, §6.5).
#[derive(Clone, Debug, PartialEq)]
pub struct HostHistoryPage {
    pub items: usize,
    pub next_cursor: Option<String>,
    pub snapshot_token: Option<String>,
}
