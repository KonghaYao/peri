use super::super::activation::{PendingRequest, PendingState};
use super::super::pending_continuation::PendingContinuationProbe;
use super::{AcpServerConfig, SharedSessions};
use crate::session::executor::ContinuationRequest;

/// 原 Loop 已退出，父任务取消后不再有执行器负责终态。与普通派发串行，
/// 只取走取消令牌仍然匹配的投递，避免迟到的提示结束新一轮恢复。
pub(in crate::host) async fn settle_cancelled_recovery(
    cfg: &AcpServerConfig,
    sessions: &SharedSessions,
    locks: &super::PromptLocks,
    session_id: &str,
    cancel: &tokio_util::sync::CancellationToken,
) {
    let lock = super::prompt_lock_for(locks, session_id).await;
    let guard = lock.lock().await;
    let origin = super::PromptOrigin::Continuation { recovery: false };
    let _dispatch = match super::admission::protect_dispatch(cfg, sessions, session_id, origin)
        .await
    {
        Ok(guard) => guard,
        Err(error) => {
            tracing::warn!(%session_id, error = %error.message, "could not settle cancelled recovery");
            drop(guard);
            // 其他宿主可能暂持派发锁。父级取消不会产生新 MQ 行，退避后请监听器
            // 复查原登记。不要在等待时阻塞本机 prompt，也不要唤醒替代实例。
            #[cfg(test)]
            super::admission_gate::wait(&format!("{session_id}:cancel_busy")).await;
            tokio::time::sleep(crate::host::activation::DISPATCH_RECHECK_BUDGET).await;
            if let Some(runtime) = cfg.session_manager.get_session(session_id) {
                if runtime.recovery_task_cancel().as_ref() == Some(cancel) {
                    runtime.v2_message_queue.request_recheck();
                }
            }
            return;
        }
    };
    let delivery = {
        let Some(runtime) = cfg.session_manager.get_session(session_id) else {
            return;
        };
        let mut slot = runtime.recovery_parent.lock();
        if !slot
            .as_ref()
            .and_then(|route| route.task.as_ref())
            .is_some_and(|task| task.cancel_token == *cancel && cancel.is_cancelled())
        {
            return;
        }
        runtime.activation.suppress();
        slot.take()
            .expect("cancelled registration still owns its delivery")
    };
    cfg.session_manager.cancel_cascade_children_for(session_id);
    super::super::recovery::deliver_child_turn(
        cfg,
        sessions,
        session_id,
        &delivery,
        super::super::recovery::ChildTurnOutcome::Finished {
            stop_reason: "cancelled",
        },
    )
    .await;
}

pub(super) async fn schedule_next(
    session_id: &str,
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    sender: &tokio::sync::mpsc::UnboundedSender<ContinuationRequest>,
) -> bool {
    let state = sessions.lock().await.get_mut(session_id).map(|state| {
        state.recovery_settlement_pending = false;
        PendingState::from_state(state)
    });
    let (pending, queue, delivering) =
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
            delivering,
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
