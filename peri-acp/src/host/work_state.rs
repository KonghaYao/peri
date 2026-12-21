//! Durable work-state settlement shared by turn admission and completion.
use peri_acp_types::session_resources::SessionResources;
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
    match origin {
        // 新用户输入以及用户取消时另行授权的一次独立子任务回调可以解除停止。
        PromptOrigin::User
        | PromptOrigin::QueuedUser
        | PromptOrigin::Continuation {
            mq_steering: false,
            pending_result: false,
            recovery: false,
        } => {
            let _write = intent_writer(thread).lock().await;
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

/// 收尾写入的有限重试：turn 已执行并提交正文，失败不能再拒绝执行，只能重试一次
/// 并让调用方记录可诊断错误。
pub(super) async fn set_work_state_with_retry(
    resources: &Arc<dyn SessionResources>,
    thread_id: &ThreadId,
    state: WorkState,
) -> Result<(), String> {
    match resources.set_work_state(thread_id, state).await {
        Ok(()) => Ok(()),
        Err(first) => match resources.set_work_state(thread_id, state).await {
            Ok(()) => Ok(()),
            Err(second) => Err(format!("{second} (first attempt: {first})")),
        },
    }
}

/// [`SessionResources::settle_work_state_after_turn`] 的有限重试；语义同
/// [`set_work_state_with_retry`]，返回是否真的写入 `idle`。
pub(super) async fn settle_work_state_with_retry(
    resources: &Arc<dyn SessionResources>,
    thread_id: &ThreadId,
) -> Result<bool, String> {
    match resources.settle_work_state_after_turn(thread_id).await {
        Ok(written) => Ok(written),
        Err(first) => match resources.settle_work_state_after_turn(thread_id).await {
            Ok(written) => Ok(written),
            Err(second) => Err(format!("{second} (first attempt: {first})")),
        },
    }
}
