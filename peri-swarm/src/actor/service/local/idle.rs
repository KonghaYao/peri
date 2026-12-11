//! Mini 的空闲退役调度器。
//!
//! 一个进程只有一个调度任务。每个键的每次 Work/Control 续期都会更新该键的唯一
//! 期限：旧期限整体替换，旧代次的迟到续期不会覆盖新代次。结构大小跟随活动键数，
//! 而不是续期次数。
//!
//! 到期只做一次复核：目录在条目临界区内同时检查代次、期限、状态与命令租约，
//! 通过后把条目翻到 `Closing{Idle}`，宿主关闭在锁外进行。被活动阻断时条目
//! 回到 `Live` 并按 `idle_retry` 重排；停止未确认时条目保留为
//! `StopUnconfirmed`，不再排期。
//!
//! 进程关闭先 [`IdleScheduler::drain`]：停止接收新期限、清空堆，并等待在途
//! 退役结束（有上限），避免与 `close_generation(ProcessExit)` 各关一次。

use std::collections::{BTreeSet, HashMap};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::actor::service::LocalSessionDirectory;

/// 一次到期扫描的结局；`Rearmed` 是下一次复核的绝对时间。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IdleStep {
    Retired,
    Rearmed(Instant),
    Stale,
    StopUnconfirmed,
}

/// 一条待触发的期限；每个键只保留最新代次的一条。
#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Deadline {
    at: Instant,
    generation: u64,
    key: String,
}

/// 有界的期限集合：按到期时间排序，同时按键保存唯一当前项。
///
/// 续期替换同一键的旧期限，因此堆大小跟随活动键数；迟到的旧代次续期只会被
/// 丢弃，既不能延迟也不能覆盖后继代次的期限。
#[derive(Default)]
struct Deadlines {
    ordered: BTreeSet<Deadline>,
    current: HashMap<String, Deadline>,
}

impl Deadlines {
    fn arm(&mut self, deadline: Deadline) {
        match self.current.get(deadline.key.as_str()) {
            Some(current) if current.generation > deadline.generation => return,
            Some(current) if current == &deadline => return,
            Some(current) => {
                let previous = current.clone();
                self.ordered.remove(&previous);
            }
            None => {}
        }
        self.ordered.insert(deadline.clone());
        self.current.insert(deadline.key.clone(), deadline);
    }

    fn take_due(&mut self, now: Instant) -> Vec<Deadline> {
        let mut due = Vec::new();
        while self.ordered.first().is_some_and(|next| next.at <= now) {
            let next = self.ordered.pop_first().expect("checked nonempty");
            self.current.remove(&next.key);
            due.push(next);
        }
        due
    }

    fn next_at(&self) -> Option<Instant> {
        self.ordered.first().map(|next| next.at)
    }

    fn len(&self) -> usize {
        self.ordered.len()
    }

    fn clear(&mut self) {
        self.ordered.clear();
        self.current.clear();
    }
}

pub(crate) struct IdleScheduler {
    directory: Weak<LocalSessionDirectory>,
    idle_after: Duration,
    retry: Duration,
    grace: Duration,
    deadlines: Mutex<Deadlines>,
    /// 新期限或关闭请求唤醒运行中的任务。
    notify: Notify,
    /// 关闭开始后不再接受新期限，扫描也不再发起退役。
    stopped: AtomicBool,
    /// 正在执行的退役数；`drain` 等它归零。
    sweeping: AtomicUsize,
    /// 在途退役结束时唤醒 `drain`。
    drained: Notify,
}

impl IdleScheduler {
    pub(crate) fn new(
        directory: Weak<LocalSessionDirectory>,
        idle_after: Duration,
        retry: Duration,
        grace: Duration,
    ) -> Arc<Self> {
        Arc::new(Self {
            directory,
            idle_after,
            retry,
            grace,
            deadlines: Mutex::new(Deadlines::default()),
            notify: Notify::new(),
            stopped: AtomicBool::new(false),
            sweeping: AtomicUsize::new(0),
            drained: Notify::new(),
        })
    }

    /// 该键在 `active_at` 之后空闲满一个周期到期。
    pub(crate) fn arm(&self, key: &str, generation: u64, active_at: Instant) {
        self.arm_at(key, generation, active_at + self.idle_after);
    }

    fn arm_at(&self, key: &str, generation: u64, at: Instant) {
        if self.stopped.load(Ordering::SeqCst) {
            return;
        }
        self.deadlines.lock().arm(Deadline {
            at,
            generation,
            key: key.to_owned(),
        });
        self.notify.notify_one();
    }

    /// 堆中的期限数；每个活动键至多一条，`drain` 之后为 0。
    pub(crate) fn pending_deadlines(&self) -> usize {
        self.deadlines.lock().len()
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.deadlines.lock().next_at()
    }

    /// 运行直到 `token` 取消或进程关闭；退出前清空堆。
    pub(crate) async fn run(&self, token: CancellationToken) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // 先登记通知再看堆，避免在两步之间错过一次 arm。
            notified.as_mut().enable();
            if self.stopped.load(Ordering::SeqCst) {
                break;
            }
            let next = self.next_deadline();
            tokio::select! {
                biased;
                () = token.cancelled() => break,
                () = notified => {}
                () = wait_until(next) => {}
            }
            if self.stopped.load(Ordering::SeqCst) || token.is_cancelled() {
                break;
            }
            self.sweep_once(Instant::now()).await;
        }
        self.stop();
    }

    /// 处理所有已到期的期限。测试用受控时间直接调用它。
    pub(crate) async fn sweep_once(&self, now: Instant) {
        let due = self.take_due(now);
        for deadline in due {
            if self.stopped.load(Ordering::SeqCst) {
                break;
            }
            self.sweeping.fetch_add(1, Ordering::SeqCst);
            let step = self.retire(&deadline, now).await;
            self.sweeping.fetch_sub(1, Ordering::SeqCst);
            self.drained.notify_waiters();
            if let IdleStep::Rearmed(at) = step {
                self.arm_at(&deadline.key, deadline.generation, at);
            }
        }
    }

    fn take_due(&self, now: Instant) -> Vec<Deadline> {
        self.deadlines.lock().take_due(now)
    }

    async fn retire(&self, deadline: &Deadline, now: Instant) -> IdleStep {
        let Some(directory) = self.directory.upgrade() else {
            return IdleStep::Stale;
        };
        directory
            .retire_idle_generation(
                &deadline.key,
                deadline.generation,
                now,
                self.idle_after,
                self.retry,
                self.grace,
            )
            .await
    }

    /// 停止定时器：不再接受新期限，待处理期限立即归零。
    pub(crate) fn stop(&self) {
        if self.stopped.swap(true, Ordering::SeqCst) {
            return;
        }
        self.deadlines.lock().clear();
        self.notify.notify_waiters();
        self.drained.notify_waiters();
    }

    /// 停止定时器并等待在途退役；`grace` 是关闭路径上的等待上限。
    pub(crate) async fn drain(&self, grace: Duration) {
        self.stop();
        let deadline = Instant::now() + grace;
        loop {
            if self.sweeping.load(Ordering::SeqCst) == 0 {
                return;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                tracing::warn!(
                    sweeping = self.sweeping.load(Ordering::SeqCst),
                    "idle retirement was still running when the process closed"
                );
                return;
            }
            let drained = self.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            if self.sweeping.load(Ordering::SeqCst) == 0 {
                return;
            }
            let _ = tokio::time::timeout(remaining, drained).await;
        }
    }
}

impl std::fmt::Debug for IdleScheduler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("IdleScheduler")
            .field("idle_after", &self.idle_after)
            .field("pending", &self.pending_deadlines())
            .field("stopped", &self.stopped.load(Ordering::SeqCst))
            .finish_non_exhaustive()
    }
}

async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
