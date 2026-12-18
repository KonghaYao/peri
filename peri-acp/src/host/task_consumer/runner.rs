//! 任务消费者共享 runner：订阅 → 基线 reconcile → 就绪 → 事件循环 → 撤就绪/
//! 200ms→5s 重连 → 5s drain abort。
//!
//! 两个消费者共享同一生命周期抓手，adapter 只通过 [`Backend`] 注入协议差异：
//! - Board 事件循环保留 live claim 跨订阅继续执行（[`Reconnect::Keep`]）；
//! - Workflow 订阅中断即取消并收口当前会话执行（[`Reconnect::Cancel`]）。
//!
//! 重连退避复用共享 [`RetryPolicy`]，在飞任务的收口复用共享
//! [`Scheduler::drain`](super::jobs::Scheduler::drain)（超时强制中止并回收）。

use std::time::Duration;

use async_trait::async_trait;
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use super::retry::{sleep_backoff, RetryPolicy};

/// 关闭/重连时等待在飞任务收口的上界；超时强制中止。
pub(crate) const DRAIN_TIMEOUT: Duration = Duration::from_secs(5);
/// 重连退避的初始等待。
const RECONNECT_INITIAL_BACKOFF: Duration = Duration::from_millis(200);
/// 重连退避上界（实例初始化中 / 重连期间不空转）。
const RECONNECT_MAX_BACKOFF: Duration = Duration::from_secs(5);

/// 订阅中断时对当前会话在飞任务的处置策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Reconnect {
    /// 保留在飞任务跨订阅继续执行（Board 的 live claim 独立续租）。
    Keep,
    /// 取消并收口当前会话的在飞任务后再重连（Workflow）。
    Cancel,
}

/// 重连策略：共享指数退避与会话内任务处置。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ReconnectPolicy {
    backoff: RetryPolicy,
    action: Reconnect,
}

impl ReconnectPolicy {
    pub(crate) const fn keep() -> Self {
        Self {
            backoff: RetryPolicy::exponential(RECONNECT_INITIAL_BACKOFF, 2, RECONNECT_MAX_BACKOFF),
            action: Reconnect::Keep,
        }
    }

    pub(crate) const fn cancel() -> Self {
        Self {
            backoff: RetryPolicy::exponential(RECONNECT_INITIAL_BACKOFF, 2, RECONNECT_MAX_BACKOFF),
            action: Reconnect::Cancel,
        }
    }

    fn backoff(&self, failed_attempt: u32) -> Duration {
        self.backoff.backoff(failed_attempt)
    }

    fn action(&self) -> Reconnect {
        self.action
    }
}

/// 消费者 adapter 与共享 runner 之间的最小契约。
#[async_trait]
pub(crate) trait Backend {
    /// 单条订阅会话：至少包含订阅句柄与建立基线所需的快照。
    type Session: Send;

    /// 结构化诊断标签。
    fn name(&self) -> &'static str;

    /// 建立订阅并读取建立基线所需的数据；失败进入重连退避。
    async fn connect(&mut self) -> Result<Self::Session, String>;

    /// 基线 reconcile：成功后才允许置就绪；失败不置就绪并按会话中断重连。
    async fn refresh(&mut self, session: &mut Self::Session) -> Result<(), String>;

    /// 单条订阅的事件循环；返回即订阅终止/需要重连。
    async fn drive(&mut self, session: Self::Session);

    /// 置/撤消费者就绪位。
    async fn set_ready(&mut self, ready: bool) -> Result<(), String>;

    /// 取消并收口在飞任务；`timeout` 内未结束的任务必须中止并返回未收口数量。
    async fn on_shutdown(&mut self, timeout: Duration) -> usize;

    /// 重连策略（退避节奏与 Keep/Cancel）。
    fn reconnect_policy(&self) -> ReconnectPolicy;
}

/// 共享消费循环。
///
/// 单条会话顺序固定为 connect → baseline refresh → ready(true) → drive →
/// ready(false)；订阅中断/基线失败按 200ms→5s 指数退避重建，成功连接后重置。
/// runner 退出时统一撤就绪并按 [`DRAIN_TIMEOUT`] 收口在飞任务。
pub(crate) async fn run<B: Backend>(backend: &mut B, cancel: &CancellationToken) {
    let policy = backend.reconnect_policy();
    let mut failures: u32 = 0;
    let mut announced = false;

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let mut session = tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            result = backend.connect() => match result {
                Ok(session) => {
                    failures = 0;
                    if announced {
                        announced = false;
                        info!(
                            target: "task.consumer",
                            consumer = backend.name(),
                            "consumer subscription re-established"
                        );
                    }
                    session
                }
                Err(error) => {
                    if let Err(ready_error) = backend.set_ready(false).await {
                        warn!(
                            target: "task.consumer",
                            consumer = backend.name(),
                            error = %ready_error,
                            "could not withdraw consumer readiness"
                        );
                    }
                    if !announced {
                        announced = true;
                        warn!(
                            target: "task.consumer",
                            consumer = backend.name(),
                            error = %error,
                            "consumer subscription unavailable; retrying"
                        );
                    } else {
                        debug!(
                            target: "task.consumer",
                            consumer = backend.name(),
                            error = %error,
                            "consumer subscription still unavailable"
                        );
                    }
                    failures = failures.saturating_add(1);
                    if !sleep_backoff(cancel, policy.backoff(failures)).await {
                        break;
                    }
                    continue;
                }
            },
        };

        let refreshed = tokio::select! {
            biased;
            _ = cancel.cancelled() => None,
            result = backend.refresh(&mut session) => Some(result),
        };
        match refreshed {
            None => break,
            Some(Err(error)) => {
                warn!(
                    target: "task.consumer",
                    consumer = backend.name(),
                    error = %error,
                    "consumer baseline reconcile failed; staying not-ready"
                );
                drop(session);
            }
            Some(Ok(())) => {
                let ready = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => None,
                    result = backend.set_ready(true) => Some(result),
                };
                match ready {
                    None => break,
                    Some(Ok(())) => {
                        tokio::select! {
                            biased;
                            _ = cancel.cancelled() => {}
                            _ = backend.drive(session) => {}
                        }
                    }
                    Some(Err(error)) => {
                        warn!(
                            target: "task.consumer",
                            consumer = backend.name(),
                            error = %error,
                            "could not mark consumer ready"
                        );
                        drop(session);
                    }
                }
            }
        }

        if cancel.is_cancelled() {
            break;
        }
        if let Err(error) = backend.set_ready(false).await {
            warn!(
                target: "task.consumer",
                consumer = backend.name(),
                error = %error,
                "could not withdraw consumer readiness"
            );
        }
        if policy.action() == Reconnect::Cancel {
            let remaining = backend.on_shutdown(DRAIN_TIMEOUT).await;
            if remaining > 0 {
                warn!(
                    target: "task.consumer",
                    consumer = backend.name(),
                    remaining,
                    "consumer tasks did not drain in time; aborted"
                );
            }
        }
        failures = failures.saturating_add(1);
        if !sleep_backoff(cancel, policy.backoff(failures)).await {
            break;
        }
    }

    if let Err(error) = backend.set_ready(false).await {
        warn!(
            target: "task.consumer",
            consumer = backend.name(),
            error = %error,
            "could not withdraw consumer readiness"
        );
    }
    let remaining = backend.on_shutdown(DRAIN_TIMEOUT).await;
    if remaining > 0 {
        warn!(
            target: "task.consumer",
            consumer = backend.name(),
            remaining,
            "consumer tasks did not drain in time; aborted"
        );
    }
}

#[cfg(test)]
#[path = "runner_test.rs"]
mod tests;
