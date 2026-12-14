//! Durable work-state settlement shared by turn admission and completion.
use peri_acp_types::session_resources::SessionResources;
use peri_acp_types::thread::{ThreadId, WorkState};
use std::sync::Arc;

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
