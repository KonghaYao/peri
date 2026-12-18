//! 任务消费者共享 runner：订阅 → 基线 reconcile → 就绪 → 事件循环 → 撤就绪/
//! 200ms→5s 重连 → 5s drain abort。
//!
//! 两个消费者共享同一生命周期抓手，adapter 只通过 [`Backend`] 注入协议差异：
//! - Board 事件循环保留 live claim 跨订阅继续执行（[`Reconnect::Keep`]），且服务端
//!   `BoardClaim` 以 ready 建立的 `state.owns` 为前提，因此先置就绪再执行基线认领；
//! - Workflow 订阅中断即取消并收口当前会话执行（[`Reconnect::Cancel`]），基线扫描
//!   只要求消费者令牌，保持 `subscribe → 基线 reconcile → ready`。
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

    /// 基线 reconcile 与就绪的先后顺序。
    ///
    /// 默认按 #1214 的 `connect → refresh → ready(true)`：Workflow 的
    /// `WorkflowAgentClaim` 只要求消费者令牌，就绪只约束新启动。返回 `true` 时
    /// runner 改为 `connect → ready(true) → refresh`：Board 服务端 `BoardClaim`
    /// 要求 `BoardConsumerReady(true)` 建立的 `state.owns`；`connect` 已完成订阅与
    /// 初始快照读取，因此基线快照仍早于就绪，只有认领在就绪后执行。
    fn ready_before_baseline(&self) -> bool {
        false
    }

    /// 单条订阅的事件循环；返回即订阅终止/需要重连。
    async fn drive(&mut self, session: Self::Session);

    /// 置/撤消费者就绪位。
    async fn set_ready(&mut self, ready: bool) -> Result<(), String>;

    /// 取消并收口在飞任务；`timeout` 内未结束的任务必须中止并返回未收口数量。
    async fn on_shutdown(&mut self, timeout: Duration) -> usize;

    /// 重连策略（退避节奏与 Keep/Cancel）。
    fn reconnect_policy(&self) -> ReconnectPolicy;
}

enum SessionStart {
    Ready,
    BaselineFailed(String),
    ReadyFailed(String),
    Cancelled,
}

async fn awaited<F: std::future::Future>(
    cancel: &CancellationToken,
    future: F,
) -> Option<F::Output> {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => None,
        output = future => Some(output),
    }
}

/// 按 adapter 声明的顺序完成基线 reconcile 与就绪；取消优先于进行中的步骤。
async fn establish<B: Backend>(
    backend: &mut B,
    session: &mut B::Session,
    cancel: &CancellationToken,
    ready_first: bool,
) -> SessionStart {
    if ready_first {
        match awaited(cancel, backend.set_ready(true)).await {
            None => return SessionStart::Cancelled,
            Some(Err(error)) => return SessionStart::ReadyFailed(error),
            Some(Ok(())) => {}
        }
    }
    match awaited(cancel, backend.refresh(session)).await {
        None => return SessionStart::Cancelled,
        Some(Err(error)) => return SessionStart::BaselineFailed(error),
        Some(Ok(())) => {}
    }
    if !ready_first {
        match awaited(cancel, backend.set_ready(true)).await {
            None => return SessionStart::Cancelled,
            Some(Err(error)) => return SessionStart::ReadyFailed(error),
            Some(Ok(())) => {}
        }
    }
    SessionStart::Ready
}

async fn withdraw_ready<B: Backend>(backend: &mut B) {
    if let Err(error) = backend.set_ready(false).await {
        warn!(
            target: "task.consumer",
            consumer = backend.name(),
            error = %error,
            "could not withdraw consumer readiness"
        );
    }
}

async fn drain_jobs<B: Backend>(backend: &mut B) {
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

/// 共享消费循环。
///
/// 单条会话顺序为 connect →（按 [`Backend::ready_before_baseline`] 决定）基线
/// refresh / ready(true) → drive。订阅中断或基线失败进入清理：需要取消的会话先
/// 收口本地任务，再撤就绪并按 200ms→5s 指数退避重建；只有完整会话（基线 reconcile
/// 与就绪都成功）建立后才重置退避计数。runner 退出时同样先取消/收口在飞任务，再
/// 撤就绪。
pub(crate) async fn run<B: Backend>(backend: &mut B, cancel: &CancellationToken) {
    let policy = backend.reconnect_policy();
    let ready_first = backend.ready_before_baseline();
    let mut failures: u32 = 0;
    let mut announced = false;

    loop {
        if cancel.is_cancelled() {
            break;
        }

        let mut session = match tokio::select! {
            biased;
            _ = cancel.cancelled() => break,
            result = backend.connect() => result,
        } {
            Ok(session) => session,
            Err(error) => {
                withdraw_ready(backend).await;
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
        };

        match establish(backend, &mut session, cancel, ready_first).await {
            SessionStart::Cancelled => break,
            SessionStart::BaselineFailed(error) => {
                warn!(
                    target: "task.consumer",
                    consumer = backend.name(),
                    error = %error,
                    "consumer baseline reconcile failed; staying not-ready"
                );
                drop(session);
            }
            SessionStart::ReadyFailed(error) => {
                warn!(
                    target: "task.consumer",
                    consumer = backend.name(),
                    error = %error,
                    "could not mark consumer ready"
                );
                drop(session);
            }
            SessionStart::Ready => {
                failures = 0;
                if announced {
                    announced = false;
                    info!(
                        target: "task.consumer",
                        consumer = backend.name(),
                        "consumer subscription re-established"
                    );
                }
                tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {}
                    _ = backend.drive(session) => {}
                }
            }
        }

        if cancel.is_cancelled() {
            break;
        }
        if policy.action() == Reconnect::Cancel {
            drain_jobs(backend).await;
        }
        withdraw_ready(backend).await;
        failures = failures.saturating_add(1);
        if !sleep_backoff(cancel, policy.backoff(failures)).await {
            break;
        }
    }

    drain_jobs(backend).await;
    withdraw_ready(backend).await;
}

#[cfg(test)]
#[path = "runner_test.rs"]
mod tests;
