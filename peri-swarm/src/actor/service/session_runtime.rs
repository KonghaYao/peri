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
    /// The host's last reported `pendingTasks` snapshot (subagents and other
    /// work that only this host can finish). `0` after a new turn starts; a new
    /// host starts at `0` because it owns no background work yet.
    pub(super) pending_background: AtomicU32,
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
            pending_background: AtomicU32::new(0),
            #[cfg(test)]
            vault_marker: false,
            gate,
            #[cfg(test)]
            steer_waiting: tokio::sync::Notify::new(),
        }
    }

    /// Background work reported by the host's last prompt reply.
    pub(super) fn pending_background(&self) -> u32 {
        self.pending_background.load(Ordering::SeqCst)
    }

    /// Record the host's `pendingTasks` snapshot; the next turn clears it.
    pub(super) fn set_pending_background(&self, pending: u32) {
        self.pending_background.store(pending, Ordering::SeqCst);
    }

    /// Re-read the host's background work and replace the snapshot.
    ///
    /// The prompt reply only says what was unsettled when the turn ended; a
    /// task that finished afterwards must stop blocking retirement.
    pub(super) async fn refresh_pending_background(&self) -> Result<u32, ChildError> {
        let pending = self.child.unsettled_background_tasks().await?;
        self.set_pending_background(pending);
        Ok(pending)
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
        if self.child.wait_for_recovery().await.map_err(child_error)? {
            return Ok(());
        }
        Err(SwarmError::new(
            ErrorKind::Conflict,
            ErrorCode::TurnInProgress,
            "the recovered session is processing durable work; retry this input after the turn",
        ))
    }

    pub(super) fn is_running(&self) -> bool {
        self.gate.is_running()
    }
}

/// A history page read back from the ACP host (`session/load`).
///
/// Paging is read-only and never becomes `swarm_items`; `swarm_items` stays the
/// single replayable record (`design §6.1`, §6.5).
#[derive(Clone, Debug, PartialEq)]
pub struct HostHistoryPage {
    pub items: usize,
    pub next_cursor: Option<String>,
    pub snapshot_token: Option<String>,
}
