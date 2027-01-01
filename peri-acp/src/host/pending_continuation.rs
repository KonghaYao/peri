use std::sync::Arc;

use peri_acp_types::session::MessageQueue;
use peri_acp_types::session_resources::SessionResources;

use super::activation::{self, PendingRequest, PendingState};
use super::{AcpServerConfig, SharedSessions};
use crate::session::SessionManager;

/// 续跑探针的三态结论：查询失败是未知，不等同于已确认有待续跑工作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PendingContinuation {
    Idle,
    Pending,
    Unknown,
}

impl PendingContinuation {
    pub(crate) fn is_pending(self) -> bool {
        matches!(self, Self::Pending)
    }
}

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
        self.pending_state(session_id).await.is_pending()
    }

    pub(crate) async fn pending_state(&self, session_id: &str) -> PendingContinuation {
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
        .is_pending()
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
        let delivering = activation.pending_turn_delivery(tasks.as_ref());
        let pending = activation::pending_request(session_id, &state, &queue, &activation).await;
        (pending, Some(queue), delivering)
    }

    pub(super) async fn expected(
        manager: &SessionManager,
        resources: &dyn SessionResources,
        session_id: &str,
        pending: &PendingRequest,
        delivering: bool,
    ) -> PendingContinuation {
        match pending {
            PendingRequest::Ready(_) => return PendingContinuation::Pending,
            PendingRequest::Retry(error) => {
                tracing::warn!(%session_id, %error, "无法确认续跑资格，不折算为待续跑工作");
                request_recheck(manager, session_id);
                return PendingContinuation::Unknown;
            }
            PendingRequest::Idle => {}
        }
        if delivering {
            return PendingContinuation::Pending;
        }
        match super::recovery::has_pending_child_results(manager, resources, session_id).await {
            Ok(true) => PendingContinuation::Pending,
            Ok(false) => PendingContinuation::Idle,
            Err(error) => {
                tracing::warn!(%session_id, %error, "无法确认下级恢复结算，不折算为待续跑工作");
                request_recheck(manager, session_id);
                PendingContinuation::Unknown
            }
        }
    }
}

fn request_recheck(manager: &SessionManager, session_id: &str) {
    if let Some(queue) = manager.v2_queue_for(session_id) {
        queue.request_recheck();
    }
}
