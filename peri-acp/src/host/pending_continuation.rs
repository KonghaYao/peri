use std::sync::Arc;

use peri_acp_types::session::MessageQueue;
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::tasks::{TaskManager, TaskOwnerHandle, TaskRecord};

use super::activation::{self, PendingRequest, PendingState};
use super::{AcpServerConfig, SharedSessions};
use crate::session::SessionManager;

pub(crate) struct PendingContinuationProbe {
    sessions: SharedSessions,
    session_manager: SessionManager,
    session_resources: Arc<dyn SessionResources>,
}

impl PendingContinuationProbe {
    pub(crate) fn new(sessions: &SharedSessions, cfg: &AcpServerConfig) -> Self {
        Self {
            sessions: Arc::clone(sessions),
            session_manager: cfg.session_manager.clone(),
            session_resources: Arc::clone(&cfg.session_resources),
        }
    }

    pub(crate) async fn pending_continuation(&self, session_id: &str) -> bool {
        let state = self
            .sessions
            .lock()
            .await
            .get(session_id)
            .map(PendingState::from_state);
        let (pending, _, delivering) = Self::check(&self.session_manager, session_id, state).await;
        Self::expected(
            &self.session_manager,
            self.session_resources.as_ref(),
            session_id,
            &pending,
            delivering,
        )
        .await
    }

    /// Rewind 已持有 sessions 锁；用提交后的快照，不从探针重入该锁。
    pub(super) async fn after_mutation(
        cfg: &AcpServerConfig,
        session_id: &str,
        state: Option<PendingState>,
    ) -> bool {
        let (pending, _, delivering) = Self::check(&cfg.session_manager, session_id, state).await;
        Self::expected(
            &cfg.session_manager,
            cfg.session_resources.as_ref(),
            session_id,
            &pending,
            delivering,
        )
        .await
    }

    /// 结算复用同一次准入查询，调用方先清理执行占位和失败水位。
    pub(super) async fn check(
        manager: &SessionManager,
        session_id: &str,
        state: Option<PendingState>,
    ) -> (PendingRequest, Option<MessageQueue>, bool) {
        let Some((state, runtime)) = state.zip(manager.get_session(session_id)) else {
            return (
                PendingRequest::Retry("session state or runtime missing".into()),
                None,
                false,
            );
        };
        let queue = runtime.v2_message_queue.clone();
        let activation = Arc::clone(&runtime.activation);
        let tasks = Arc::clone(&runtime.task_manager);
        drop(runtime);
        // Terminal delivery commits to MQ before retiring its task. Read in
        // the opposite order, so a transfer between snapshots cannot hide
        // both the active producer and its newly committed activation.
        let delivering = expects_delivery(tasks.as_ref());
        let pending = activation::pending_request(session_id, &state, &queue, &activation).await;
        (pending, Some(queue), delivering)
    }

    pub(super) async fn expected(
        manager: &SessionManager,
        resources: &dyn SessionResources,
        session_id: &str,
        pending: &PendingRequest,
        delivering: bool,
    ) -> bool {
        match pending {
            PendingRequest::Ready(_) => return true,
            PendingRequest::Retry(error) => {
                tracing::warn!(%session_id, %error, "无法确认自动续跑，保守上报 pendingContinuation");
                return true;
            }
            PendingRequest::Idle => {}
        }
        delivering
            || super::recovery::has_pending_child_results(manager, resources, session_id).await
    }
}

fn expects_delivery(tasks: &dyn TaskManager) -> bool {
    let active = tasks.active_count_including_children();
    if active == 0 {
        return tasks.has_pending_deliveries();
    }
    // Child work may not be visible in the flat snapshot. Only subtract
    // identified live monitors. An outstanding delivery still owns its Turn.
    let monitors = tasks
        .snapshot()
        .tasks
        .iter()
        .filter(|task| is_live_monitor(task))
        .count();
    active > monitors || tasks.has_pending_deliveries()
}

fn is_live_monitor(task: &TaskRecord) -> bool {
    task.status == "running"
        && matches!(
            task.external_owner.as_ref().map(|owner| &owner.handle),
            Some(TaskOwnerHandle::Monitor { .. })
        )
}
