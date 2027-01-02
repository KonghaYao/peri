//! Durable work-state settlement shared by turn admission and completion.
use peri_acp_types::session_resources::{
    SessionResourceError, SessionResourceErrorKind, SessionResources,
};
use peri_acp_types::thread::{ThreadId, WorkState};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::prompt_dispatch::PromptOrigin;

/// 只串行化主动授权的令牌验证与写入、同一 thread 的 Stop 写入。分片有界，
/// 不依赖会话仍然挂载，也不持 sessions 锁等待存储。被动来源由存储自己裁决。
pub(super) fn intent_writer(thread: &ThreadId) -> &'static Mutex<()> {
    static WRITERS: [Mutex<()>; 256] = [const { Mutex::const_new(()) }; 256];
    let mut key = DefaultHasher::new();
    thread.hash(&mut key);
    &WRITERS[key.finish() as usize % WRITERS.len()]
}

pub(super) async fn begin_work(
    resources: &dyn SessionResources,
    thread: &ThreadId,
    origin: PromptOrigin,
    token: &CancellationToken,
) -> peri_acp_types::session_resources::SessionResourceResult<bool> {
    let _write = intent_writer(thread).lock().await;
    match origin {
        PromptOrigin::User | PromptOrigin::QueuedUser => {
            if token.is_cancelled() {
                return Ok(false);
            }
            resources.set_work_state(thread, WorkState::Working).await?;
            Ok(true)
        }
        PromptOrigin::Scheduled | PromptOrigin::Continuation { .. } => {
            resources.try_begin_automatic_work(thread).await
        }
    }
}

/// 仅瞬时存储故障适合立即重试；确定性拒绝（只读、冲突、损坏）重试只会重复无效 IO。
fn work_state_retryable(error: &SessionResourceError) -> bool {
    matches!(
        error.kind(),
        SessionResourceErrorKind::Unavailable { .. }
            | SessionResourceErrorKind::Timeout
            | SessionResourceErrorKind::PersistenceUncertain { .. }
    )
}

/// 收尾写入的有限重试：turn 已执行并提交正文，失败不能再拒绝执行，只能对可重试
/// 故障重试一次并让调用方记录可诊断错误。
pub(super) async fn stop_work_with_retry(
    resources: &Arc<dyn SessionResources>,
    thread_id: &ThreadId,
    inputs: &[peri_acp_types::messages::MessageId],
) -> Result<(), String> {
    match resources.stop_work_for_inputs(thread_id, inputs).await {
        Ok(()) => Ok(()),
        Err(first) if !work_state_retryable(&first) => Err(first.to_string()),
        Err(first) => match resources.stop_work_for_inputs(thread_id, inputs).await {
            Ok(()) => Ok(()),
            Err(second) => Err(format!("{second} (first attempt: {first})")),
        },
    }
}

/// [`SessionResources::settle_work_state_after_turn`] 的有限重试；语义同
/// [`stop_work_with_retry`]，返回是否真的写入 `idle`。
pub(super) async fn settle_work_state_with_retry(
    resources: &Arc<dyn SessionResources>,
    thread_id: &ThreadId,
) -> Result<bool, String> {
    match resources.settle_work_state_after_turn(thread_id).await {
        Ok(written) => Ok(written),
        Err(first) if !work_state_retryable(&first) => Err(first.to_string()),
        Err(first) => match resources.settle_work_state_after_turn(thread_id).await {
            Ok(written) => Ok(written),
            Err(second) => Err(format!("{second} (first attempt: {first})")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::work_state_retryable;
    use peri_acp_types::session_resources::{SessionResourceError, SessionResourceErrorKind};

    #[test]
    fn only_transient_storage_errors_are_retried() {
        for kind in [
            SessionResourceErrorKind::Unavailable {
                detail: "busy".into(),
            },
            SessionResourceErrorKind::Timeout,
            SessionResourceErrorKind::PersistenceUncertain { thread_id: None },
        ] {
            assert!(work_state_retryable(&SessionResourceError::new(kind)));
        }
        for kind in [
            SessionResourceErrorKind::ReadOnlyStore,
            SessionResourceErrorKind::Conflict {
                detail: "stopped".into(),
            },
            SessionResourceErrorKind::Corrupt {
                detail: "bad".into(),
            },
            SessionResourceErrorKind::Unsupported,
        ] {
            assert!(!work_state_retryable(&SessionResourceError::new(kind)));
        }
    }
}
