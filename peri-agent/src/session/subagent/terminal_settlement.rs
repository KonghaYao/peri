//! child 终态结算：终态、工作意图与结果消息的 MQ 接纳共用一次提交。
//!
//! 后台 task 是唯一的终态写入者。三次独立写入之间崩溃会留下
//! 「子任务已结束、父会话没收到结果」（`docs/design/17-session-durability.md`「Child 终态」）；
//! 后端一次提交，未实现原子操作则返回 Unsupported。

use std::sync::Arc;

use peri_acp_types::session::MqInput;
use peri_acp_types::session_resources::{
    SessionResourceError, SessionResourceErrorKind, SessionResourceResult, SessionResources,
};
use peri_acp_types::tasks::{BgTaskKind, OnBgCompleteFn};
use peri_acp_types::thread::{AgentStatus, ThreadId, WorkState};

use crate::agent::events::BackgroundTaskResult;

/// 没有结果可投递时的终态结算（后台执行体收尾）。
///
/// 终态与工作意图由资源侧同一次提交；未实现原子操作则拒绝。child 已是终态时是幂等 no-op，不覆盖既有终态。
pub(super) async fn settle_terminal_without_result(
    store: &dyn SessionResources,
    child: &ThreadId,
    status: AgentStatus,
) -> Result<(), String> {
    store
        .settle_terminal_without_result(child, status, WorkState::after_agent_terminal(status))
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

/// 终态结果要接纳到的 thread：通常是父会话，恢复期可能是 child 自己。
#[derive(Clone)]
pub struct TerminalMqRoute {
    pub store: Arc<dyn SessionResources>,
    pub target: ThreadId,
}

impl TerminalMqRoute {
    /// Only transient store failures allow retry with the frozen terminal input.
    pub fn can_retry(error: &SessionResourceError) -> bool {
        matches!(
            error.kind(),
            SessionResourceErrorKind::Unavailable { .. }
                | SessionResourceErrorKind::Timeout
                | SessionResourceErrorKind::PersistenceUncertain { .. }
        )
    }

    async fn commit(
        &self,
        child: &ThreadId,
        status: AgentStatus,
        message: &MqInput,
    ) -> SessionResourceResult<()> {
        self.store
            .finalize_child_terminal(
                child,
                status,
                WorkState::after_agent_terminal(status),
                &self.target,
                message.clone(),
            )
            .await
            .map(|_| ())
    }

    /// 两种 child 执行路径都按同一份已冻结的正文结算。仅短暂故障允许重试，
    /// 冲突不能通过另写一条普通 MQ 消息绕过。
    pub async fn settle_message(
        &self,
        child: &ThreadId,
        status: AgentStatus,
        message: &MqInput,
    ) -> SessionResourceResult<()> {
        match self.commit(child, status, message).await {
            Err(error) if Self::can_retry(&error) => {
                tokio::task::yield_now().await;
                self.commit(child, status, message).await
            }
            result => result,
        }
    }

    /// 把未确认的原子投递交给现有的会话补投器。同步入口的首次调用只报告已知
    /// 失败；后续由会话的阻塞池按原节奏重试，不占用 RCRA 或新建定时任务。
    pub fn pending_delivery(
        &self,
        child: ThreadId,
        status: AgentStatus,
        message: MqInput,
        error: &SessionResourceError,
        notify: Option<OnBgCompleteFn>,
    ) -> Option<OnBgCompleteFn> {
        if !Self::can_retry(error) {
            return None;
        }
        let route = self.clone();
        let first_error = parking_lot::Mutex::new(Some(error.to_string()));
        Some(Arc::new(move |result, kind| {
            if let Some(error) = first_error.lock().take() {
                return Err(error);
            }
            crate::agent::async_tasks::delivery::block_on_delivery(async {
                route
                    .commit(&child, status, &message)
                    .await
                    .map_err(|error| error.to_string())
            })?;
            if let Some(notify) = notify.as_ref() {
                notify(result, kind)?;
            }
            Ok(())
        }))
    }

    #[cfg(test)]
    pub(super) async fn settle(
        &self,
        child: &str,
        status: AgentStatus,
        result: &BackgroundTaskResult,
    ) -> Result<(), String> {
        let message = settlement_message(result);
        self.settle_message(&child.to_owned(), status, &message)
            .await
            .map_err(|error| error.to_string())
    }
}

/// 任务目录对取消清理会把 success 改为 false。原子提交已冻结结果，
/// 同一投递 ID 的通知必须重用该结论，取消投影仍由任务目录维护。
pub(super) fn atomic_result_notification(notify: OnBgCompleteFn, success: bool) -> OnBgCompleteFn {
    Arc::new(move |result, kind| {
        if result.success == success {
            return notify(result, kind);
        }
        let mut original = result.clone();
        original.success = success;
        notify(&original, kind)
    })
}

/// 结果消息与常规投递共用同一条规范投影（稳定身份 = 重放幂等的依据）。
pub(super) fn settlement_message(
    result: &BackgroundTaskResult,
) -> peri_acp_types::session::MqInput {
    crate::session::async_router::AsyncRouter::background_result_message(result, BgTaskKind::Agent)
        .into_mq_input()
}

#[cfg(test)]
#[path = "terminal_settlement_test.rs"]
mod tests;
