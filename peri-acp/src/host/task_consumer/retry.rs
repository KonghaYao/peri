//! 任务消费者共享的重试原语。
//!
//! 两个消费者需要不同的停止条件，但共享退避节奏与取消感知：
//! - [`until_cancelled`]：工作流结果回填必须保留已计算的结果直到服务器接受，仅在取消时退出；
//! - [`bounded`]：Board 结算回执有尝试上限，`claim_lost` 等不可重试错误立即终止。
//!
//! 尝试序号从 1 开始；退避等待可被取消打断，取消优先于计时器完成。

use std::future::Future;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// 由失败尝试序号计算下一次退避时长的策略。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct RetryPolicy {
    initial: Duration,
    max: Duration,
    growth: Growth,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Growth {
    Linear,
    Exponential(u32),
}

impl RetryPolicy {
    /// 线性退避：第 n 次失败后等待 `min(initial × n, max)`。
    pub(crate) const fn linear(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max,
            growth: Growth::Linear,
        }
    }

    /// 指数退避：第 n 次失败后等待 `min(initial × factor^(n-1), max)`。
    pub(crate) const fn exponential(initial: Duration, factor: u32, max: Duration) -> Self {
        Self {
            initial,
            max,
            growth: Growth::Exponential(factor),
        }
    }

    /// 第 `failed_attempt` 次尝试失败（从 1 开始）后的等待时长。
    pub(crate) fn backoff(&self, failed_attempt: u32) -> Duration {
        let multiplier: u128 = match self.growth {
            Growth::Linear => u128::from(failed_attempt.max(1)),
            Growth::Exponential(factor) => {
                u128::from(factor).saturating_pow(failed_attempt.saturating_sub(1))
            }
        };
        let nanos = self
            .initial
            .as_nanos()
            .saturating_mul(multiplier)
            .min(self.max.as_nanos());
        Duration::from_nanos(nanos.min(u128::from(u64::MAX)) as u64)
    }
}

/// 等待 `delay`；取消先到返回 `false`。
pub(crate) async fn sleep_backoff(cancel: &CancellationToken, delay: Duration) -> bool {
    tokio::select! {
        biased;
        _ = cancel.cancelled() => false,
        _ = tokio::time::sleep(delay) => true,
    }
}

/// 无限重试一次操作直到成功或取消。
///
/// `attempt` 收到本轮从 1 开始的尝试序号并自行记录错误诊断；成功返回 `Some(T)`，
/// 已取消或在退避中取消返回 `None`。已取消时不发起首次尝试。
pub(crate) async fn until_cancelled<T, E, F, Fut>(
    policy: RetryPolicy,
    cancel: &CancellationToken,
    mut attempt: F,
) -> Option<T>
where
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut attempt_no: u32 = 0;
    loop {
        if cancel.is_cancelled() {
            return None;
        }
        attempt_no = attempt_no.saturating_add(1);
        match attempt(attempt_no).await {
            Ok(value) => return Some(value),
            Err(_) => {
                if !sleep_backoff(cancel, policy.backoff(attempt_no)).await {
                    return None;
                }
            }
        }
    }
}

/// 有界重试：最多发起 `max_attempts` 次尝试。
///
/// 首次尝试不会被预先取消跳过（结算/确认仍有一次成功机会）；取消只打断退避等待，
/// 并返回最后一次错误。每次失败先经 `should_retry(attempt, &error)` 判定，返回
/// `false` 的错误（如 `claim_lost`）立即原样返回；达到上限时也返回最后一次错误。
pub(crate) async fn bounded<T, E, F, Fut, P>(
    max_attempts: u32,
    policy: RetryPolicy,
    cancel: &CancellationToken,
    mut should_retry: P,
    mut attempt: F,
) -> Result<T, E>
where
    P: FnMut(u32, &E) -> bool,
    F: FnMut(u32) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    debug_assert!(
        max_attempts > 0,
        "bounded retry requires at least one attempt"
    );
    let mut attempt_no: u32 = 0;
    loop {
        attempt_no = attempt_no.saturating_add(1);
        match attempt(attempt_no).await {
            Ok(value) => return Ok(value),
            Err(error) => {
                if attempt_no >= max_attempts || !should_retry(attempt_no, &error) {
                    return Err(error);
                }
                if !sleep_backoff(cancel, policy.backoff(attempt_no)).await {
                    return Err(error);
                }
            }
        }
    }
}

#[cfg(test)]
#[path = "retry_test.rs"]
mod tests;
