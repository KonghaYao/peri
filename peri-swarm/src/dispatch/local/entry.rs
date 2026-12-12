//! 目录条目的状态机：代次、命令租约、等待者与关闭入口。
//!
//! 状态只在 `parking_lot` 临界区内改变；调用者在拿到 `Arc` 句柄之后才等待，因此
//! 一个键的 store、ACP 或关闭等待不会占住目录锁。条目与代次一一对应：新一代是
//! 新的 `KeyEntry`，旧代次迟到的完成只作用于自己的条目。

use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{CloseReason, EntryState};
use crate::actor::service::AcpSwarmService;

/// 命令的作用域分类。
///
/// `Read` 不续期空闲期限；`Work`/`Control` 续期。控制命令与工作命令走同一条
/// 租约路径，但不会进入冷键的准入队列。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum CommandClass {
    Read,
    Work,
    Control,
}

impl CommandClass {
    fn renews_idle(self) -> bool {
        !matches!(self, Self::Read)
    }
}

/// 一次成功取到的命令租约；drop 时归还计数。
pub(crate) struct EntryLease {
    entry: Arc<KeyEntry>,
    class: CommandClass,
}

impl EntryLease {
    pub(crate) fn executor(&self) -> &Arc<AcpSwarmService> {
        self.entry.executor()
    }

    pub(crate) fn generation(&self) -> u64 {
        self.entry.generation()
    }
}

impl Drop for EntryLease {
    fn drop(&mut self) {
        self.entry.release_command(self.class);
    }
}

/// 等待命令的 future 在超时前被取消时也必须归还计数。
struct WaitingCommand<'a>(&'a KeyEntry);

impl Drop for WaitingCommand<'_> {
    fn drop(&mut self) {
        self.0.inner.lock().waiting -= 1;
    }
}

/// 取租约失败：条目已被移除（重新寻址）、关闭等待超预算，或停止未确认。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum AcquireOutcome {
    Removed,
    Closing { since: Instant },
    StopUnconfirmed { report: String },
}

/// 开始关闭的结果。
pub(crate) enum BeginClose {
    Started(CloseGuard),
    AlreadyClosing,
    StopUnconfirmed { report: String },
    Removed,
}

/// 空闲到期复核的结果。
///
/// 复核代次、期限、状态与命令租约都在同一个条目临界区内完成；只有
/// [`Self::Started`] 会让调用方在锁外关闭宿主。
pub(crate) enum IdleBegin {
    Started(CloseGuard),
    /// 尚未到期或仍有命令租约；`Instant` 是下一次复核的绝对时间。
    NotDue(Instant),
    /// 代次已被移除/替换，或另一条路径已经在关闭它。
    Stale,
    StopUnconfirmed {
        report: String,
    },
}

/// 进入可能已产生副作用的关闭步骤后，未取得停止证明不能重新开放。
pub(crate) struct CloseGuard {
    entry: Arc<KeyEntry>,
    settled: bool,
    require_proof: bool,
}

impl CloseGuard {
    pub(crate) fn require_proof(&mut self) {
        self.require_proof = true;
    }

    pub(crate) fn removed(mut self) {
        self.settled = true;
        self.entry.mark_removed();
    }

    /// 关闭未确认：条目保留并阻断重入，直到进程退出。
    pub(crate) fn stop_unconfirmed(mut self, report: String) {
        self.settled = true;
        self.entry.mark_stop_unconfirmed(report);
    }

    pub(crate) fn reopen(mut self) {
        self.settled = true;
        self.entry.reopen();
    }
}

impl Drop for CloseGuard {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if self.require_proof {
            self.entry
                .mark_stop_unconfirmed("close_cancelled".to_owned());
        } else {
            self.entry.reopen();
            // A cancelled close leaves a live generation that still needs an
            // idle deadline; nothing else may arm it until the next Work.
            self.entry.touch();
        }
    }
}

/// 续期回调：`(generation, 最新活动时间)`。
type TouchHook = Arc<dyn Fn(u64, Instant) + Send + Sync>;

/// 一个键的一个代次。
pub(crate) struct KeyEntry {
    generation: u64,
    executor: Arc<AcpSwarmService>,
    inner: Mutex<EntryInner>,
    notify: Notify,
    /// 续期之后的回调；目录装入空闲调度器的 `arm`。
    on_touch: Mutex<Option<TouchHook>>,
}

struct EntryInner {
    state: EntryState,
    /// 正在执行、持有租约的命令数。
    commands: usize,
    /// 正在等待状态变化的命令数（初始化等待由 `InitGate` 单独计数）。
    waiting: usize,
    /// 最近一次 Work/Control 的活动时间；空闲期限以它为锚点。
    last_active: Instant,
}

impl KeyEntry {
    pub(crate) fn new(generation: u64, executor: Arc<AcpSwarmService>) -> Self {
        Self {
            generation,
            executor,
            inner: Mutex::new(EntryInner {
                state: EntryState::Live,
                commands: 0,
                waiting: 0,
                last_active: Instant::now(),
            }),
            notify: Notify::new(),
            on_touch: Mutex::new(None),
        }
    }

    pub(crate) fn executor(&self) -> &Arc<AcpSwarmService> {
        &self.executor
    }

    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// 取一个命令租约；`Closing` 时按 `budget` 等待状态变化。
    pub(crate) async fn acquire(
        self: &Arc<Self>,
        class: CommandClass,
        budget: Duration,
    ) -> Result<EntryLease, AcquireOutcome> {
        let deadline = Instant::now() + budget;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            // 先登记通知再复核状态，避免在两步之间错过一次状态变化。
            notified.as_mut().enable();
            let closing_since = {
                let mut inner = self.inner.lock();
                let since = match &inner.state {
                    EntryState::Live => {
                        inner.commands += 1;
                        return Ok(EntryLease {
                            entry: Arc::clone(self),
                            class,
                        });
                    }
                    EntryState::Removed => return Err(AcquireOutcome::Removed),
                    EntryState::StopUnconfirmed { report, .. } => {
                        return Err(AcquireOutcome::StopUnconfirmed {
                            report: report.clone(),
                        });
                    }
                    EntryState::Closing { since, .. } => *since,
                };
                inner.waiting += 1;
                since
            };
            let waiting = WaitingCommand(self);
            let changed = tokio::time::timeout_at(deadline, notified).await.is_ok();
            drop(waiting);
            if !changed {
                return Err(AcquireOutcome::Closing {
                    since: closing_since,
                });
            }
        }
    }

    /// 只读探测：仅在 `Live` 时取租约，不等待。列表叠加层不得为一次读触发关闭。
    pub(crate) fn try_acquire(self: &Arc<Self>, class: CommandClass) -> Option<EntryLease> {
        let mut inner = self.inner.lock();
        if !matches!(&inner.state, EntryState::Live) {
            return None;
        }
        inner.commands += 1;
        Some(EntryLease {
            entry: Arc::clone(self),
            class,
        })
    }

    /// 封闭入口。状态复核与翻转在同一临界区内完成；实际排空在锁外。
    pub(crate) fn begin_closing(self: &Arc<Self>, reason: CloseReason) -> BeginClose {
        let mut inner = self.inner.lock();
        let retrying = match &inner.state {
            EntryState::Live => false,
            EntryState::Closing { .. } => return BeginClose::AlreadyClosing,
            EntryState::Removed => return BeginClose::Removed,
            EntryState::StopUnconfirmed { .. }
                if reason == CloseReason::ProcessExit && self.executor.owns_shutdown_handle() =>
            {
                true
            }
            EntryState::StopUnconfirmed { report, .. } => {
                return BeginClose::StopUnconfirmed {
                    report: report.clone(),
                }
            }
        };
        inner.state = EntryState::Closing {
            reason,
            since: Instant::now(),
        };
        // A queued initialization must not attach the successor's session.
        self.executor.set_retired(true);
        drop(inner);
        tracing::info!(
            generation = self.generation,
            reason = reason.as_str(),
            retrying,
            "local key generation is closing"
        );
        BeginClose::Started(CloseGuard {
            entry: Arc::clone(self),
            settled: false,
            require_proof: retrying,
        })
    }

    /// 空闲到期的关闭入口：代次、期限、状态与租约在同一临界区内复核。
    ///
    /// 返回 [`IdleBegin::Started`] 之后宿主关闭在锁外进行；`NotDue` 让调用方
    /// 按最新活动时间或复审间隔重新排期。
    pub(crate) fn begin_idle_close(
        self: &Arc<Self>,
        generation: u64,
        now: Instant,
        idle_after: Duration,
        retry: Duration,
    ) -> IdleBegin {
        let mut inner = self.inner.lock();
        if self.generation != generation {
            return IdleBegin::Stale;
        }
        match &inner.state {
            EntryState::Live => {
                if inner.commands > 0 || self.executor.has_activity() {
                    // A lease that entered before the deadline still wins: a
                    // Read does not renew, so re-check shortly after it leaves.
                    return IdleBegin::NotDue(now + retry);
                }
                let due = inner.last_active + idle_after;
                if due > now {
                    return IdleBegin::NotDue(due);
                }
                inner.state = EntryState::Closing {
                    reason: CloseReason::Idle,
                    since: now,
                };
                self.executor.set_retired(true);
                drop(inner);
                tracing::info!(
                    generation = self.generation,
                    reason = CloseReason::Idle.as_str(),
                    "local key generation is closing"
                );
                IdleBegin::Started(CloseGuard {
                    entry: Arc::clone(self),
                    settled: false,
                    require_proof: false,
                })
            }
            EntryState::Closing { .. } => IdleBegin::Stale,
            EntryState::StopUnconfirmed { report, .. } => IdleBegin::StopUnconfirmed {
                report: report.clone(),
            },
            EntryState::Removed => IdleBegin::Stale,
        }
    }

    /// 等待一个正在关闭的条目离开 `Closing`；`true` 表示状态已变化。
    pub(crate) async fn wait_closed(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if !matches!(&self.inner.lock().state, EntryState::Closing { .. }) {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                return !matches!(&self.inner.lock().state, EntryState::Closing { .. });
            }
        }
    }

    /// 等待已进入的命令租约归还；返回 `false` 表示预算内仍有命令。
    ///
    /// 删除在锁外排空这一窗口：条目已翻到 `Closing`，不会再有新租约，但删除
    /// 事务不能与仍在读写的旧命令并行。
    pub(crate) async fn wait_commands_drained(&self, budget: Duration) -> bool {
        let deadline = Instant::now() + budget;
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.inner.lock().commands == 0 {
                return true;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() || tokio::time::timeout(remaining, notified).await.is_err() {
                return self.inner.lock().commands == 0;
            }
        }
    }

    fn mark_removed(self: &Arc<Self>) {
        let mut inner = self.inner.lock();
        inner.state = EntryState::Removed;
        drop(inner);
        tracing::debug!(generation = self.generation, "local key generation removed");
        self.notify.notify_waiters();
    }

    fn mark_stop_unconfirmed(self: &Arc<Self>, report: String) {
        let mut inner = self.inner.lock();
        let reason = match &inner.state {
            EntryState::Closing { reason, .. } => *reason,
            _ => CloseReason::Delete,
        };
        inner.state = EntryState::StopUnconfirmed { reason, report };
        drop(inner);
        tracing::warn!(
            generation = self.generation,
            reason = reason.as_str(),
            "local key generation stop was not confirmed; it stays addressable"
        );
        self.notify.notify_waiters();
    }

    fn reopen(self: &Arc<Self>) {
        let mut inner = self.inner.lock();
        if matches!(&inner.state, EntryState::Removed) {
            return;
        }
        self.executor.set_retired(false);
        inner.state = EntryState::Live;
        drop(inner);
        self.notify.notify_waiters();
    }

    fn release_command(&self, class: CommandClass) {
        let idle = {
            let mut inner = self.inner.lock();
            // 发布最后一份租约归还与更新空闲锚点必须是同一次状态转换。
            if class.renews_idle() {
                self.touch_locked(&mut inner);
            }
            inner.commands -= 1;
            inner.commands == 0
        };
        if idle {
            // Only the last release can unblock a delete drain.
            self.notify.notify_waiters();
        }
    }

    /// 当前状态、命令租约数与等待者数（诊断用；一次读取一个条目）。
    pub(crate) fn observe(&self) -> (EntryState, usize, usize) {
        let inner = self.inner.lock();
        (inner.state.clone(), inner.commands, inner.waiting)
    }

    /// Work/Control 之后续期；空闲期限以它为锚点。
    ///
    /// 续期与“推入新的调度期限”是同一动作：目录装入的 hook 会把最新活动
    /// 时间交给空闲调度器，读取路径不调用它。
    pub(crate) fn touch(&self) {
        self.touch_locked(&mut self.inner.lock());
    }

    fn touch_locked(&self, inner: &mut EntryInner) {
        inner.last_active = Instant::now();
        if matches!(inner.state, EntryState::Live) {
            // 回调只操作定时器，不能反向取条目或目录锁。
            if let Some(hook) = self.on_touch.lock().as_ref() {
                hook(self.generation, inner.last_active);
            }
        }
    }

    /// 装入续期回调；目录用它把每一次 Work/Control（含活动凭证释放）排进
    /// 空闲调度器。后装覆盖先装。
    pub(crate) fn set_touch_hook(&self, hook: TouchHook) {
        *self.on_touch.lock() = Some(hook);
    }

    #[cfg(test)]
    pub(crate) fn last_active(&self) -> Instant {
        self.inner.lock().last_active
    }
}
