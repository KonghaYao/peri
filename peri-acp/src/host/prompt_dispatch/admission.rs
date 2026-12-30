//! 共享派发入口的线程互斥、取消与准入撤回。
use super::{AcpError, AcpServerConfig, PromptOrigin, SharedSessions};
use crate::host::dispatch_lock;
use crate::host::work_state::{settle_work_state_with_retry, stop_work_with_retry};
use peri_acp_types::thread::ThreadId;
use std::sync::Arc;

/// 同一会话内的短准备先结束，随后只尝试一次跨进程取锁。等待期间不持 sessions。
pub(super) async fn protect_dispatch(
    cfg: &AcpServerConfig,
    sessions: &SharedSessions,
    session_id: &str,
    origin: PromptOrigin,
) -> Result<(ThreadId, dispatch_lock::Guard), AcpError> {
    let thread = sessions
        .lock()
        .await
        .get(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session not found"))?
        .thread_id
        .clone();
    let activation = cfg
        .session_manager
        .get_session(session_id)
        .map(|runtime| Arc::clone(&runtime.activation));
    let _preparing = match &activation {
        Some(activation) => Some(activation.preparation.lock().await),
        None => None,
    };
    let resources = cfg.session_manager.session_resources();
    let error = match dispatch_lock::acquire(resources.as_ref(), &thread).await {
        Ok(Some(guard)) => return Ok((thread, guard)),
        Ok(None) => AcpError::new(-32020, "Session is busy; retry after the current turn")
            .with_data(serde_json::json!({"reason": "session_busy", "sessionId": session_id})),
        Err(detail) => AcpError::new(
            -32603,
            format!("Session dispatch lock unavailable: {detail}"),
        )
        .with_data(
            serde_json::json!({"reason": "dispatch_lock_unavailable", "sessionId": session_id}),
        ),
    };
    if matches!(origin, PromptOrigin::Continuation { recovery: true }) {
        super::mark_recovery_launch_failed(cfg, session_id);
    }
    Err(error)
}

/// `working` 提交后、模型调用前的最终取消事实。
pub(super) enum PostCommitCancellation {
    /// 没有取消事实，可以进入执行器。
    Open,
    /// Stop 已生效：durable 工作意图必须回到 `stopped`。
    Stop,
    /// 会话关闭/失效：本轮从未开始，只撤回本次写入的 `working`。
    Aborted,
}

/// 读取提交工作意图之后的取消事实；会话已移除按失效处理。
pub(super) async fn post_commit_cancellation(
    sessions: &SharedSessions,
    session_id: &str,
) -> PostCommitCancellation {
    let sessions = sessions.lock().await;
    match sessions.get(session_id) {
        Some(state) if state.closing || state.close_in_flight > 0 => {
            PostCommitCancellation::Aborted
        }
        Some(state)
            if state
                .cancel_token
                .as_ref()
                .is_some_and(|token| token.is_cancelled()) =>
        {
            PostCommitCancellation::Stop
        }
        Some(_) => PostCommitCancellation::Open,
        None => PostCommitCancellation::Aborted,
    }
}

/// 撤回本轮已提交但从未执行的工作意图。
///
/// Stop 已生效时回到 `stopped`；其他取消只把仍为 `working` 的状态结算为 `idle`，
/// 不覆盖并发 Stop 已落库的 `stopped`。
pub(super) async fn withdraw_unstarted_work_intent(
    cfg: &AcpServerConfig,
    session_id: &str,
    thread: &ThreadId,
    stopped: bool,
) {
    let resources = cfg.session_manager.session_resources();
    let result = if stopped {
        let inputs = cfg
            .session_manager
            .get_session(session_id)
            .map(|runtime| runtime.activation.inputs())
            .unwrap_or_default();
        stop_work_with_retry(resources, thread, &inputs).await
    } else {
        settle_work_state_with_retry(resources, thread)
            .await
            .map(|_| ())
    };
    if let Err(error) = result {
        tracing::error!(
            session_id,
            thread_id = %thread,
            %error,
            "work state withdrawal before prompt failed"
        );
    }
}

/// 回滚本轮在准入段发布的内存标记。
///
/// 用户 prompt 与队列输入在准入段发布 `cancel_token`（与关闭闸门同锁），续跑
/// 入口额外持有 `continuation_in_flight`。任何在 `run_prompt` 之前的确定性失败
/// 都必须在释放 prompt lock 前撤销，否则关闭/恢复会把从未开跑的轮次误判为在飞。
/// 只撤销 `admitted_cancel` 指定的令牌：令牌可能已被后续轮次替换，按身份比较
/// 避免误清（#196 P2 复审）。
pub(super) async fn rollback_turn_admission(
    cfg: &AcpServerConfig,
    sessions: &SharedSessions,
    session_id: &str,
    is_continuation: bool,
    admitted_cancel: Option<&tokio_util::sync::CancellationToken>,
) {
    let mut sessions = sessions.lock().await;
    if let Some(state) = sessions.get_mut(session_id) {
        if admitted_cancel.is_some_and(|token| state.cancel_token.as_ref() == Some(token)) {
            state.cancel_token = None;
            // The listener may have observed B while the old token made
            // scheduling impossible. Preserve only the failed input's block.
            if let Some(runtime) = cfg.session_manager.get_session(session_id) {
                runtime.activation.record_failed_attempt();
                runtime.v2_message_queue.request_recheck();
            }
        }
        if is_continuation {
            state.continuation_in_flight = false;
        }
    }
}
