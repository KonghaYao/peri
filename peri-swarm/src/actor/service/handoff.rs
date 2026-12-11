//! 受管任务与执行移交。
//!
//! 受理在收据提交后把 turn 交给 [`TurnHandoff`]：登记任务与取得活动凭证必须
//! 在返回前完成，调用方的 HTTP future 被丢弃也不能取消 turn。Mini 用
//! [`LocalHandoff`] 在进程内登记；Cluster 用 `RivetHandoff`（`wait_until`）。
//!
//! [`ManualHandoff`] 是测试接缝：受理只入队，由测试显式 `run_next()`，因此可以
//! 稳定观察“已受理、未启动”的控制点；它不返回任何执行句柄给生产调用方。

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::activity::{ActivityKind, ActivityLedger};
use super::turn_job::TurnJob;
use super::*;
use crate::observability::LifecycleCounters;

/// 执行者登记的所有后台任务。
///
/// `track`/`spawn` 只接受已拥有的 future；计数在 `spawn` 之前增加，关闭时
/// `drain` 等待归零或有界超时。
#[derive(Debug, Default)]
pub(crate) struct ManagedTasks {
    active: AtomicUsize,
    idle: tokio::sync::Notify,
    /// 进程级在途任务计数；`None` 保持独立执行者（测试）的既有行为。
    counters: Option<LifecycleCounters>,
}

struct TaskGuard {
    tasks: Arc<ManagedTasks>,
}

impl Drop for TaskGuard {
    fn drop(&mut self) {
        if self.tasks.active.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.tasks.idle.notify_waiters();
        }
        if let Some(counters) = &self.tasks.counters {
            counters.managed_task_finished();
        }
    }
}

impl ManagedTasks {
    #[cfg(test)]
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 汇报到进程级 `managed_tasks`；只增删计数，不改变任务语义。
    pub(crate) fn new_counted(counters: LifecycleCounters) -> Arc<Self> {
        Arc::new(Self {
            counters: Some(counters),
            ..Self::default()
        })
    }

    pub(crate) fn active(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// 登记并启动一个任务；返回的 handle 可以丢弃，任务不会被取消。
    pub(crate) fn spawn<F>(self: &Arc<Self>, future: F) -> JoinHandle<F::Output>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
    {
        self.register();
        let guard = TaskGuard {
            tasks: Arc::clone(self),
        };
        tokio::spawn(async move {
            let _guard = guard;
            future.await
        })
    }

    /// 登记并启动一个任务，在登记计数归零之后运行 `release`。
    ///
    /// 初始化任务用它把「任务已结束」与「共享结果已发布」分开：等待者不得在
    /// `settle_unstarted_turns` 仍可能把本次初始化读成 turn owner 时被唤醒。
    pub(crate) fn spawn_releasing<F, R>(self: &Arc<Self>, future: F, release: R) -> JoinHandle<()>
    where
        F: std::future::Future + Send + 'static,
        F::Output: Send + 'static,
        R: FnOnce(F::Output) + Send + 'static,
    {
        self.register();
        let guard = TaskGuard {
            tasks: Arc::clone(self),
        };
        tokio::spawn(async move {
            let output = future.await;
            drop(guard);
            release(output);
        })
    }

    fn register(&self) {
        self.active.fetch_add(1, Ordering::SeqCst);
        if let Some(counters) = &self.counters {
            counters.managed_task_started();
        }
    }

    /// 等待所有已登记任务结束；返回超时后仍未完成的数量。
    pub(crate) async fn drain(&self, grace: Duration) -> usize {
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            let notified = self.idle.notified();
            tokio::pin!(notified);
            // 先登记通知再读计数，避免在两步之间错过最后一次唤醒。
            notified.as_mut().enable();
            if self.active.load(Ordering::SeqCst) == 0 {
                return 0;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return self.active.load(Ordering::SeqCst);
            }
        }
    }
}

/// 把一个 turn 交给执行者。
#[async_trait::async_trait]
pub(crate) trait TurnHandoff: Send + Sync {
    /// 同步登记；返回前任务必须已被持有（Mini）或已被引擎保活（Rivet）。
    fn hand_off(&self, job: TurnJob);

    /// 同步首轮：执行责任仍归 handoff，调用方只等待终态。
    async fn run(&self, job: TurnJob) -> Result<(), SwarmError> {
        let (sender, receiver) = oneshot::channel();
        self.hand_off(job.with_completion(sender));
        match receiver.await {
            Ok(result) => result,
            Err(_) => Err(SwarmError::upstream_unavailable("turn_handoff_lost")),
        }
    }

    /// 关闭时等待受管任务；返回未完成数。
    async fn drain(&self, _grace: Duration) -> usize {
        0
    }
}

/// Mini 的执行移交：先取得活动凭证，再 `tokio::spawn` 并登记。
pub(crate) struct LocalHandoff {
    tasks: Arc<ManagedTasks>,
    activity: Arc<ActivityLedger>,
}

impl LocalHandoff {
    pub(crate) fn new(tasks: Arc<ManagedTasks>, activity: Arc<ActivityLedger>) -> Self {
        Self { tasks, activity }
    }
}

#[async_trait::async_trait]
impl TurnHandoff for LocalHandoff {
    fn hand_off(&self, job: TurnJob) {
        // 先登记活动再 spawn：任务首次被 poll 之前也不能被当成空闲。
        let lease = self.activity.acquire(ActivityKind::Turn);
        let handle = self.tasks.spawn(async move {
            let _lease = lease;
            job.run().await;
        });
        // 登记已经完成；丢弃 handle 不会取消任务。
        drop(handle);
    }

    async fn drain(&self, grace: Duration) -> usize {
        self.tasks.drain(grace).await
    }
}

/// 测试接缝：受理只入队，由测试显式执行。
///
/// 同步 `run` 直接内联执行，模拟“首轮等待结果”；异步 `hand_off` 留在队列，
/// 让测试先断言 202 之后的持久事实，再触发任务。
#[derive(Default)]
pub struct ManualHandoff {
    queue: Mutex<VecDeque<TurnJob>>,
}

impl std::fmt::Debug for ManualHandoff {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ManualHandoff")
            .field("pending", &self.pending())
            .finish()
    }
}

impl ManualHandoff {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 尚未执行的 turn 数。
    #[must_use]
    pub fn pending(&self) -> usize {
        self.queue.lock().len()
    }

    /// 执行最早入队的 turn。
    pub async fn run_next(&self) -> Option<Result<(), SwarmError>> {
        let job = self.queue.lock().pop_front()?;
        Some(job.run_inline().await)
    }
}

#[async_trait::async_trait]
impl TurnHandoff for ManualHandoff {
    fn hand_off(&self, job: TurnJob) {
        self.queue.lock().push_back(job);
    }

    async fn run(&self, job: TurnJob) -> Result<(), SwarmError> {
        job.run_inline().await
    }

    async fn drain(&self, _grace: Duration) -> usize {
        self.pending()
    }
}
