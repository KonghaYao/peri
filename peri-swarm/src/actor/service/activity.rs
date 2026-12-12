//! 执行者的活动凭证：按类别计数、释放通知与退役 hook。
//!
//! 一份凭证在登记工作**之前**取得、在任务结束之后释放，因此“已受理但尚未首次
//! poll”的窗口也不会被误判为空闲。计数只属于一个执行者代次：宿主替换会换一个
//! `SessionRuntime`，但执行者与它的目录条目仍然是同一代。
//!
//! [`ActivityLedger::released`] 供空闲调度器等待“最后一份凭证释放”；目录把
//! `entry.touch()` 装成 release hook，使 Work/Control、订阅和后台任务的结束都
//! 续期同一条空闲期限。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use tokio::sync::Notify;

use crate::observability::LifecycleCounters;

/// 活动凭证的类别；只用于诊断与分项计数，退役判定看总数。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ActivityKind {
    /// 受理提交：收据落库到 handoff 完成。
    Commit,
    /// 已移交的 turn 执行。
    Turn,
    /// 答复中的审批（取件、投递、落库）。
    Approval,
    /// 退役/替换中的停止与结算写入。
    StopWrite,
    /// 已建立的 SSE 接收端。
    Subscription,
}

impl ActivityKind {
    pub(crate) const ALL: [Self; 5] = [
        Self::Commit,
        Self::Turn,
        Self::Approval,
        Self::StopWrite,
        Self::Subscription,
    ];

    fn index(self) -> usize {
        match self {
            Self::Commit => 0,
            Self::Turn => 1,
            Self::Approval => 2,
            Self::StopWrite => 3,
            Self::Subscription => 4,
        }
    }

    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Turn => "turn",
            Self::Approval => "approval",
            Self::StopWrite => "stop_write",
            Self::Subscription => "subscription",
        }
    }
}

/// 一个执行者的活动凭证账本。
pub(crate) struct ActivityLedger {
    /// 跨类别移交期间，分别累加多个原子快照可能漏掉交接双方。
    active: AtomicUsize,
    counts: [AtomicUsize; ActivityKind::ALL.len()],
    /// 每次释放都唤醒；空闲调度器用它重算期限。
    released: Notify,
    /// 释放之后的续期回调；目录装入 `KeyEntry::touch`。
    on_release: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    /// 进程级生命周期计数；`None` 保持纯测试装配的既有行为。
    counters: Option<LifecycleCounters>,
}

impl std::fmt::Debug for ActivityLedger {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ActivityLedger")
            .field("counts", &self.snapshot())
            .finish_non_exhaustive()
    }
}

impl Default for ActivityLedger {
    fn default() -> Self {
        Self {
            active: AtomicUsize::new(0),
            counts: std::array::from_fn(|_| AtomicUsize::new(0)),
            released: Notify::new(),
            on_release: Mutex::new(None),
            counters: None,
        }
    }
}

impl ActivityLedger {
    #[cfg(test)]
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    /// 装配进程级计数：受理提交、审批、停止写入与订阅按类别汇报。
    ///
    /// `Turn` 不在活动账本里计数：它同时覆盖 Mini 的本地移交，而跨模式的
    /// `active_turns` 由 [`super::control::TurnGate`] 汇报，避免同一 turn 计两次。
    pub(crate) fn new_counted(counters: LifecycleCounters) -> Arc<Self> {
        Arc::new(Self {
            counters: Some(counters),
            ..Self::default()
        })
    }

    /// 取得一份凭证；调用方必须在登记工作之前完成。
    pub(crate) fn acquire(self: &Arc<Self>, kind: ActivityKind) -> ActivityLease {
        self.active.fetch_add(1, Ordering::SeqCst);
        self.counts[kind.index()].fetch_add(1, Ordering::SeqCst);
        if let Some(counters) = &self.counters {
            record_start(counters, kind);
        }
        ActivityLease {
            ledger: Arc::clone(self),
            kind,
        }
    }

    /// 所有类别的凭证总数；退役判定的 `activity` 项。
    pub(crate) fn total(&self) -> usize {
        self.active.load(Ordering::SeqCst)
    }

    /// 单一类别的凭证数；测试与诊断用。
    pub(crate) fn count(&self, kind: ActivityKind) -> usize {
        self.counts[kind.index()].load(Ordering::SeqCst)
    }

    /// 按类别的计数快照（诊断日志）。
    pub(crate) fn snapshot(&self) -> Vec<(&'static str, usize)> {
        ActivityKind::ALL
            .iter()
            .map(|kind| (kind.as_str(), self.count(*kind)))
            .collect()
    }

    /// 最后一份凭证释放时会被唤醒；等待方必须先登记再复核总数。
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn released(&self) -> &Notify {
        &self.released
    }

    /// 装入释放回调；后装覆盖先装。
    pub(crate) fn set_release_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        *self.on_release.lock() = Some(hook);
    }
}

/// 持有期间该执行者被视为有活动；drop 归还计数并通知。
#[derive(Debug)]
pub(crate) struct ActivityLease {
    ledger: Arc<ActivityLedger>,
    kind: ActivityKind,
}

impl Drop for ActivityLease {
    fn drop(&mut self) {
        self.ledger.counts[self.kind.index()].fetch_sub(1, Ordering::SeqCst);
        if let Some(counters) = &self.ledger.counters {
            record_finish(counters, self.kind);
        }
        // 先取出回调再调用：hook 可能再次登记活动，不能持有锁。
        let hook = self.ledger.on_release.lock().clone();
        if let Some(hook) = hook {
            hook();
        }
        // 归零前先刷新期限，防止最后一次释放与空闲关闭之间丢失续期。
        self.ledger.active.fetch_sub(1, Ordering::SeqCst);
        self.ledger.released.notify_waiters();
    }
}

impl super::AcpSwarmService {
    pub(crate) fn has_activity(&self) -> bool {
        self.activity.total() != 0 || self.tasks.active() != 0
    }
}

fn record_start(counters: &LifecycleCounters, kind: ActivityKind) {
    match kind {
        ActivityKind::Commit => counters.commit_started(),
        ActivityKind::Approval => counters.approval_started(),
        ActivityKind::StopWrite => counters.stop_write_started(),
        ActivityKind::Subscription => counters.subscription_opened(),
        // `active_turns` is reported by the turn gate for both modes.
        ActivityKind::Turn => {}
    }
}

fn record_finish(counters: &LifecycleCounters, kind: ActivityKind) {
    match kind {
        ActivityKind::Commit => counters.commit_finished(),
        ActivityKind::Approval => counters.approval_finished(),
        ActivityKind::StopWrite => counters.stop_write_finished(),
        ActivityKind::Subscription => counters.subscription_closed(),
        ActivityKind::Turn => {}
    }
}
