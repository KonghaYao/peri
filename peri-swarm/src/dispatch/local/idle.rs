//! Mini 的空闲退役调度器。
//!
//! 每个键至多一条期限；同代续期替换旧值，旧代不覆盖新代。取出期限与登记
//! 在途关闭在同一临界区内完成。完成时只结算取出的那条期限，避免覆盖新续期。
//! 不同键有界并行，慢宿主不会阻塞所有其它到期键。

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Weak};
use std::time::Duration;

use futures::StreamExt;
use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::LocalSessionDirectory;

/// 避免大批空闲键同时占用所有数据库连接。
const MAX_PARALLEL_RETIREMENTS: usize = 4;

/// 一次到期扫描的结局；`Rearmed` 是下一次复核的绝对时间。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum IdleStep {
    Retired,
    Rearmed(Instant),
    Stale,
    StopUnconfirmed,
}

#[derive(Clone, Eq, PartialEq, Ord, PartialOrd)]
struct Deadline {
    at: Instant,
    generation: u64,
    key: String,
}

/// `ordered` 只含待触发项，`current` 还含取出后正在复核的项。
#[derive(Default)]
struct Deadlines {
    ordered: BTreeSet<Deadline>,
    current: HashMap<String, Deadline>,
    sweeping: usize,
    stopped: bool,
}

impl Deadlines {
    fn arm(&mut self, deadline: Deadline) -> bool {
        if self.stopped {
            return false;
        }
        if let Some(current) = self.current.get(&deadline.key) {
            if current.generation > deadline.generation || current == &deadline {
                return false;
            }
            self.ordered.remove(current);
        }
        self.ordered.insert(deadline.clone());
        self.current.insert(deadline.key.clone(), deadline);
        true
    }

    fn disarm(&mut self, key: &str, generation: u64) {
        if let Some(deadline) = self.current.get(key) {
            if deadline.generation == generation {
                self.ordered.remove(deadline);
                self.current.remove(key);
            }
        }
    }
}

/// 扫描被取消时也释放在途计数。已进入关闭阶段的条目由 CloseGuard 保留停止证明。
struct Sweep<'a> {
    scheduler: &'a IdleScheduler,
    deadline: Deadline,
    rearm: Option<Instant>,
}

impl Drop for Sweep<'_> {
    fn drop(&mut self) {
        let mut state = self.scheduler.deadlines.lock();
        state.sweeping -= 1;
        let drained = state.sweeping == 0;
        let mut rearmed = false;
        if state.current.get(&self.deadline.key) == Some(&self.deadline) {
            state.current.remove(&self.deadline.key);
            if let Some(at) = self.rearm {
                rearmed = state.arm(Deadline {
                    at,
                    ..self.deadline.clone()
                });
            }
        }
        drop(state);
        if drained {
            self.scheduler.drained.notify_waiters();
        }
        if rearmed {
            self.scheduler.notify.notify_one();
        }
    }
}

pub(crate) struct IdleScheduler {
    directory: Weak<LocalSessionDirectory>,
    idle_after: Duration,
    retry: Duration,
    grace: Duration,
    deadlines: Mutex<Deadlines>,
    notify: Notify,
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
            retry: retry.max(Duration::from_millis(1)),
            grace,
            deadlines: Mutex::new(Deadlines::default()),
            notify: Notify::new(),
            drained: Notify::new(),
        })
    }

    pub(crate) fn arm(&self, key: &str, generation: u64, active_at: Instant) {
        let changed = self.deadlines.lock().arm(Deadline {
            at: active_at + self.idle_after,
            generation,
            key: key.to_owned(),
        });
        if changed {
            self.notify.notify_one();
        }
    }

    /// 删除不必等待上一次空闲期限自然到期。
    pub(crate) fn disarm(&self, key: &str, generation: u64) {
        self.deadlines.lock().disarm(key, generation);
    }

    pub(crate) fn pending_deadlines(&self) -> usize {
        self.deadlines.lock().ordered.len()
    }

    pub(crate) async fn run(&self, token: CancellationToken) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let next = {
                let state = self.deadlines.lock();
                if state.stopped {
                    break;
                }
                state.ordered.first().map(|next| next.at)
            };
            tokio::select! {
                biased;
                () = token.cancelled() => break,
                () = notified => {}
                () = wait_until(next) => {}
            }
            if token.is_cancelled() {
                break;
            }
            self.sweep_once(Instant::now()).await;
        }
        self.stop();
    }

    /// 仅取当前并发窗口的到期项，尚未开始的关闭可被 drain 一次性撤销。
    pub(crate) async fn sweep_once(&self, now: Instant) {
        let due = std::iter::from_fn(|| self.take_due(now));
        futures::stream::iter(due)
            .for_each_concurrent(MAX_PARALLEL_RETIREMENTS, |mut sweep| async move {
                let step = self.retire(&sweep.deadline, now).await;
                if let IdleStep::Rearmed(at) = step {
                    sweep.rearm = Some(at);
                }
                drop(sweep);
            })
            .await;
    }

    fn take_due(&self, now: Instant) -> Option<Sweep<'_>> {
        let mut state = self.deadlines.lock();
        if state.stopped || state.ordered.first()?.at > now {
            return None;
        }
        let deadline = state.ordered.pop_first()?;
        state.sweeping += 1;
        Some(Sweep {
            scheduler: self,
            deadline,
            rearm: None,
        })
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

    pub(crate) fn stop(&self) {
        let mut state = self.deadlines.lock();
        state.stopped = true;
        state.ordered.clear();
        state.current.clear();
        drop(state);
        self.notify.notify_waiters();
    }

    pub(crate) async fn drain(&self, grace: Duration) {
        self.stop();
        let deadline = Instant::now() + grace;
        loop {
            let drained = self.drained.notified();
            tokio::pin!(drained);
            drained.as_mut().enable();
            if self.deadlines.lock().sweeping == 0 {
                return;
            }
            if tokio::time::timeout_at(deadline, drained).await.is_err() {
                let sweeping = self.deadlines.lock().sweeping;
                if sweeping > 0 {
                    tracing::warn!(sweeping, "idle retirements still pending at shutdown");
                }
                return;
            }
        }
    }
}

impl std::fmt::Debug for IdleScheduler {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let state = self.deadlines.lock();
        formatter
            .debug_struct("IdleScheduler")
            .field("idle_after", &self.idle_after)
            .field("pending", &state.ordered.len())
            .field("stopped", &state.stopped)
            .finish_non_exhaustive()
    }
}

async fn wait_until(at: Option<Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}
