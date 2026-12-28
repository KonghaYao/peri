use super::super::activation::{PendingRequest, PendingState};
use super::super::pending_continuation::PendingContinuationProbe;
use super::{AcpServerConfig, SharedSessions};
use crate::session::executor::ContinuationRequest;

pub(super) async fn schedule_next(
    session_id: &str,
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    sender: &tokio::sync::mpsc::UnboundedSender<ContinuationRequest>,
) -> bool {
    let state = sessions.lock().await.get_mut(session_id).map(|state| {
        state.continuation_mq_steering_pending = false;
        PendingState::from_state(state)
    });
    let (pending, queue, tasks) =
        PendingContinuationProbe::check(&cfg.session_manager, session_id, state).await;
    let expected = cfg
        .session_manager
        .get_caps(session_id)
        .uses_event_schema_two()
        && PendingContinuationProbe::expected(
            &cfg.session_manager,
            cfg.session_resources.as_ref(),
            session_id,
            &pending,
            tasks.as_deref(),
        )
        .await;
    match pending {
        PendingRequest::Ready(request) => {
            if sender.send(request).is_err() {
                tracing::error!(%session_id, "continuation scheduling failed: channel closed");
            }
        }
        PendingRequest::Retry(error) => {
            // 查询失败不能消耗唤醒；由 listener 在原退避规则下重查。
            tracing::warn!(%session_id, %error, "continuation pending check failed; requesting listener recheck");
            if let Some(queue) = queue {
                queue.request_recheck();
            }
        }
        PendingRequest::Idle => {}
    }
    expected
}
