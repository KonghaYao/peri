use std::sync::atomic::Ordering;
use std::sync::Arc;

use peri_acp_types::session::MessageQueue;
use tokio::sync::mpsc;

use super::{task_scope, AcpServerConfig, SessionState, SharedSessions};
use crate::session::executor::ContinuationRequest;
use crate::session::SessionActivation;
use crate::transport::types::AcpError;

/// 查询失败后的重查退避：有界、可观察，不忙等。
const ACTIVATION_RETRY_INITIAL: std::time::Duration = std::time::Duration::from_millis(50);
const ACTIVATION_RETRY_MAX: std::time::Duration = std::time::Duration::from_secs(1);

/// 调度二次资格检查可占用 prompt lock 等待查询恢复的总时限。
///
/// 只吸收瞬时存储故障；超出后交还 listener，避免长时间阻塞同会话的用户输入。
pub(super) const DISPATCH_RECHECK_BUDGET: std::time::Duration = std::time::Duration::from_secs(1);

/// 调度二次资格查询的可失败重查：与激活 listener 共用同一退避节奏。
///
/// `Err` 表示存储无法回答，不能折叠成「没有工作」；同一轮 dispatch 的多次查询
/// 共享 `deadline`，预算耗尽后返回最后一次错误，由调用方
/// [`MessageQueue::request_recheck`] 保留重查责任。
pub(super) async fn checked_dispatch_query<T, E, F, Fut>(
    session_id: &str,
    query: &'static str,
    deadline: tokio::time::Instant,
    mut run: F,
) -> Result<T, String>
where
    E: std::fmt::Display,
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<T, E>>,
{
    let mut retry_delay = ACTIVATION_RETRY_INITIAL;
    loop {
        match run().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let error = error.to_string();
                let giving_up = tokio::time::Instant::now() + retry_delay > deadline;
                tracing::warn!(
                    %session_id,
                    query,
                    %error,
                    retry_after_ms = retry_delay.as_millis() as u64,
                    exhausted = giving_up,
                    "continuation dispatch query failed; bounded recheck"
                );
                if giving_up {
                    return Err(error);
                }
                tokio::time::sleep(retry_delay).await;
                retry_delay = (retry_delay * 2).min(ACTIVATION_RETRY_MAX);
            }
        }
    }
}

/// 调度准入只需要这几个布尔事实；复制后必须释放 sessions 锁，再查询 MQ。
pub(super) struct PendingState {
    pub closing: bool,
    pub cancel_active: bool,
    pub continuation_in_flight: bool,
}

impl PendingState {
    pub(super) fn from_state(state: &SessionState) -> Self {
        Self {
            closing: state.closing,
            cancel_active: state.cancel_token.is_some(),
            continuation_in_flight: state.continuation_in_flight,
        }
    }
}

/// 激活检查的结论：`Retry` 表示存储暂时无法回答，唤醒没有被判定为「无工作」。
pub(super) enum PendingRequest {
    Ready(ContinuationRequest),
    Idle,
    Retry(String),
}

pub(super) async fn pending_request(
    session_id: &str,
    state: &PendingState,
    queue: &MessageQueue,
    activation: &SessionActivation,
) -> PendingRequest {
    if state.closing || state.cancel_active || state.continuation_in_flight {
        return PendingRequest::Idle;
    }
    match activation.can_activate(queue).await {
        Ok(true) => PendingRequest::Ready(ContinuationRequest {
            session_id: session_id.to_owned(),
            recovery: false,
        }),
        Ok(false) => PendingRequest::Idle,
        Err(error) => PendingRequest::Retry(error.to_string()),
    }
}

pub(super) fn ensure_listener(
    session_id: &str,
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    sender: &mpsc::UnboundedSender<ContinuationRequest>,
) -> Result<(), AcpError> {
    start_listener(session_id, sessions, cfg, sender, false)
}

/// A resumed idle session can own a live child without owning a Loop. Listen
/// for the first new grant without interpreting a stopped queue as new work.
pub(super) fn observe_resumed(
    session_id: &str,
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    sender: &mpsc::UnboundedSender<ContinuationRequest>,
) -> Result<(), AcpError> {
    start_listener(session_id, sessions, cfg, sender, true)
}

fn start_listener(
    session_id: &str,
    sessions: &SharedSessions,
    cfg: &AcpServerConfig,
    sender: &mpsc::UnboundedSender<ContinuationRequest>,
    mut dormant: bool,
) -> Result<(), AcpError> {
    let runtime = cfg
        .session_manager
        .get_session(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session runtime not found"))?;
    let activation = Arc::clone(&runtime.activation);
    if activation.listener_started.swap(true, Ordering::AcqRel) {
        return Ok(());
    }
    let queue = runtime.v2_message_queue.clone();
    let cancellation = runtime.cancel_token.clone();
    drop(runtime);
    let mut wake = queue.subscribe_wake();
    let shutdown = cfg.host_task_spawner.shutdown_token();
    let manager = cfg.session_manager.clone();
    let sessions = Arc::clone(sessions);
    let session_id = session_id.to_owned();
    let sender = sender.clone();
    let listener_activation = Arc::clone(&activation);
    let result = cfg.host_task_spawner.spawn(
        task_scope::HostTaskOwnerKind::Session,
        task_scope::HostTaskKind::SessionActivation,
        async move {
            let mut retry_delay = ACTIVATION_RETRY_INITIAL;
            let mut cancel_notified: Option<tokio_util::sync::CancellationToken> = None;
            loop {
                if cancellation.is_cancelled() || shutdown.is_cancelled() {
                    return;
                }
                wake.borrow_and_update();
                let (pending, recovery_cancel) = {
                    let sessions = tokio::select! {
                        biased;
                        _ = cancellation.cancelled() => return,
                        _ = shutdown.cancelled() => return,
                        sessions = sessions.lock() => sessions,
                    };
                    let Some(state) = sessions.get(&session_id) else {
                        return;
                    };
                    let Some(runtime) = manager.get_session(&session_id) else {
                        return;
                    };
                    if !Arc::ptr_eq(&runtime.activation, &listener_activation) {
                        return;
                    }
                    (
                        PendingState::from_state(state),
                        runtime.recovery_task_cancel(),
                    )
                };
                let mut lookup_failure = None;
                if dormant {
                    if listener_activation.is_allowed() || listener_activation.user_stopped() {
                        dormant = false;
                    } else {
                        match manager
                            .session_resources()
                            .load_session_meta(queue.thread_id())
                            .await
                        {
                            Ok(meta)
                                if !meta.agent_status.is_terminal()
                                    && meta.work_state
                                        == peri_acp_types::thread::WorkState::Working =>
                            {
                                listener_activation.try_allow();
                                dormant = false;
                            }
                            Ok(_) => {}
                            Err(error) => lookup_failure = Some(error.to_string()),
                        }
                    }
                }
                let request = match lookup_failure {
                    Some(error) => PendingRequest::Retry(error),
                    None => {
                        pending_request(&session_id, &pending, &queue, &listener_activation).await
                    }
                };
                match request {
                    PendingRequest::Ready(request) => {
                        retry_delay = ACTIVATION_RETRY_INITIAL;
                        if sender.send(request).is_err() {
                            tracing::error!(%session_id, "session activation channel closed");
                            return;
                        }
                    }
                    PendingRequest::Idle => retry_delay = ACTIVATION_RETRY_INITIAL,
                    PendingRequest::Retry(error) => {
                        // 查询失败不是「没有工作」：保留重查责任，指数退避且封顶，
                        // 不忙等也不把已消费的唤醒丢掉。
                        tracing::warn!(
                            %session_id,
                            %error,
                            retry_after_ms = retry_delay.as_millis(),
                            "session activation query failed; retrying"
                        );
                        let stopped = tokio::select! {
                            biased;
                            _ = cancellation.cancelled() => true,
                            _ = shutdown.cancelled() => true,
                            _ = tokio::time::sleep(retry_delay) => false,
                        };
                        if stopped {
                            return;
                        }
                        retry_delay = (retry_delay * 2).min(ACTIVATION_RETRY_MAX);
                        continue;
                    }
                }
                // 父级取消只在取消边沿提示调度器一次；重复唤醒不再重发请求。
                let cancelled_recovery = recovery_cancel
                    .as_ref()
                    .filter(|token| token.is_cancelled())
                    .cloned();
                if cancelled_recovery.is_none() {
                    cancel_notified = None;
                } else if cancel_notified.as_ref() != cancelled_recovery.as_ref()
                    && !pending.cancel_active
                    && !pending.continuation_in_flight
                    && !pending.closing
                {
                    cancel_notified = cancelled_recovery;
                    if sender
                        .send(ContinuationRequest {
                            session_id: session_id.clone(),
                            recovery: false,
                        })
                        .is_err()
                    {
                        tracing::error!(%session_id, "recovery cancellation channel closed");
                        return;
                    }
                }
                // 冷恢复 child 在两次 Loop 之间也能被父级取消。取消发生前等待取消
                // 边沿并回到循环顶部发送一次；已发送后只等新的 MQ 信号。
                let wait_for_wake = async {
                    if let Some(token) = recovery_cancel.filter(|token| {
                        !token.is_cancelled()
                            && !pending.cancel_active
                            && !pending.continuation_in_flight
                            && !pending.closing
                    }) {
                        tokio::select! {
                            changed = wake.changed() => return changed.is_ok(),
                            _ = token.cancelled() => return true,
                        }
                    }
                    wake.changed().await.is_ok()
                };
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => return,
                    _ = shutdown.cancelled() => return,
                    changed = wait_for_wake => {
                        if !changed { return; }
                    }
                }
            }
        },
    );
    if let Err(error) = result {
        activation.listener_started.store(false, Ordering::Release);
        return Err(AcpError::new(
            -32010,
            format!("session activation unavailable: {error:?}"),
        ));
    }
    Ok(())
}

/// 测试面便捷断言；生产路径直接使用推进器与锁内 `activation_ids` 复核。
#[cfg(test)]
pub(super) async fn mq_allowed(cfg: &AcpServerConfig, session_id: &str) -> bool {
    mq_allowed_checked(cfg, session_id).await.unwrap_or(false)
}

/// MQ 唤醒门禁的可失败形态：`Err` 表示无法判断，调用方必须保留重查责任。
#[cfg(test)]
pub(super) async fn mq_allowed_checked(
    cfg: &AcpServerConfig,
    session_id: &str,
) -> Result<bool, String> {
    let Some(runtime) = cfg.session_manager.get_session(session_id) else {
        return Ok(false);
    };
    if runtime.cancel_token.is_cancelled() {
        return Ok(false);
    }
    let activation = Arc::clone(&runtime.activation);
    let queue = runtime.v2_message_queue.clone();
    drop(runtime);
    activation
        .can_activate(&queue)
        .await
        .map_err(|error| error.to_string())
}
