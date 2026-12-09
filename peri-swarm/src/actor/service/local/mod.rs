//! 按键目录的本机调度状态（P4 slice A 状态机 + slice B 准入）。
//!
//! 目录的每条记录属于一个**代次**：一个 `KeyEntry` 只服务一个执行者，代次在条目
//! 创建时单调分配、永不复用。命令先取得条目租约再调用执行者；删除先把条目翻到
//! `Closing`，成功后按代次移除，因此「删除已返回、条目尚未移除」的窗口里不会有
//! 新的创建复用旧执行者。
//!
//! 共享初始化由 [`InitGate`] 承担：一个键同时只有一个初始化任务，等待者共享成功、
//! 失败、panic 与超时；等待者放弃不会撤销初始化。所有状态锁都在短临界区内使用，
//! 锁内不做任何 `await`。
//!
//! 冷键的初始化还受目录级准入约束（[`LocalAdmission`]）：同时初始化的键数有上限，
//! 超出的命令按 FIFO 排队或收到 503；同一键的并发命令共享一个名额，已有宿主的
//! 命令与控制命令不进入队列。

mod admission;
mod entry;
mod idle;
mod init;

#[cfg(test)]
#[path = "admission_test.rs"]
mod admission_test;
#[cfg(test)]
#[path = "directory_test.rs"]
mod directory_test;
#[cfg(test)]
#[path = "entry_test.rs"]
mod entry_test;
#[cfg(test)]
#[path = "idle_test.rs"]
mod idle_test;
#[cfg(test)]
#[path = "init_test.rs"]
mod init_test;

pub(crate) use admission::LocalAdmission;
pub(crate) use entry::{AcquireOutcome, BeginClose, CommandClass, EntryLease, IdleBegin, KeyEntry};
pub(crate) use idle::{IdleScheduler, IdleStep};
pub(crate) use init::{spawn_init_task, InitGate};

use std::time::Duration;

/// 单命令等待共享初始化的默认上限（毫秒）。
pub(crate) const DEFAULT_INIT_WAIT_MS: u64 = 30_000;
/// 等待正在关闭的旧代次的默认上限（毫秒）。
pub(crate) const DEFAULT_RETIRE_WAIT_MS: u64 = 10_000;
/// 同时初始化的键数默认上限。
pub(crate) const DEFAULT_MAX_INITIALIZING: usize = 32;
/// 准入队列默认上限（键数）。
pub(crate) const DEFAULT_MAX_INIT_WAITERS: usize = 128;
/// 单命令等待准入名额的默认上限（毫秒）。
pub(crate) const DEFAULT_ADMISSION_WAIT_MS: u64 = 30_000;
/// 空闲退役被活动阻断后的复审间隔（毫秒）。
pub(crate) const DEFAULT_IDLE_RETRY_MS: u64 = 5_000;
/// 单键关闭的默认宽限（毫秒）。
pub(crate) const DEFAULT_RETIRE_GRACE_MS: u64 = 5_000;

/// 条目关闭的原因；`Idle` 由 Mini 的空闲退役使用（slice D），`HostLost` 由
/// Cluster 的宿主丢失回调使用（slice C2）。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CloseReason {
    Idle,
    Delete,
    ProcessExit,
    HostLost,
}

impl CloseReason {
    #[must_use]
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Delete => "delete",
            Self::ProcessExit => "process_exit",
            Self::HostLost => "host_lost",
        }
    }
}

/// 条目状态机。
///
/// `Live` 是唯一允许取命令租约的状态；`Closing` 之后要么回到 `Live`（关闭失败），
/// 要么进入 `Removed`（关闭确认，条目可以按代次移除），要么进入
/// `StopUnconfirmed`（停止未确认，保留阻断依据直到进程退出）。
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) enum EntryState {
    Live,
    Closing {
        reason: CloseReason,
        since: tokio::time::Instant,
    },
    StopUnconfirmed {
        reason: CloseReason,
        report: String,
    },
    Removed,
}

/// 本机目录的等待预算与容量。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LocalOptions {
    /// 单个命令等待共享初始化的上限。
    pub init_wait_budget: Duration,
    /// 命令等待一个正在关闭的旧代次的上限。
    pub retire_wait_budget: Duration,
    /// 同时初始化的键数上限；同一键的并发命令共享一个名额。
    pub max_initializing: usize,
    /// 准入队列能容纳的键数上限；再多的冷键命令直接 503。
    pub max_init_waiters: usize,
    /// 单命令等待准入名额的上限。
    pub admission_wait_budget: Duration,
    /// 空闲多久后退役该键的宿主；`None` 关闭（`new()` 与既有测试语义）。
    ///
    /// 只有 Mini 装配会启用它（`assemble_mini` + `PERI_SWARM_SESSION_IDLE_SECS`）。
    pub idle_after: Option<Duration>,
    /// 空闲退役被活动阻断后的复审间隔。
    pub idle_retry: Duration,
    /// 单键关闭的宽限，也用作进程关闭时等待在途退役的上限。
    pub retire_grace: Duration,
}

impl Default for LocalOptions {
    fn default() -> Self {
        Self {
            init_wait_budget: Duration::from_millis(DEFAULT_INIT_WAIT_MS),
            retire_wait_budget: Duration::from_millis(DEFAULT_RETIRE_WAIT_MS),
            max_initializing: DEFAULT_MAX_INITIALIZING,
            max_init_waiters: DEFAULT_MAX_INIT_WAITERS,
            admission_wait_budget: Duration::from_millis(DEFAULT_ADMISSION_WAIT_MS),
            idle_after: None,
            idle_retry: Duration::from_millis(DEFAULT_IDLE_RETRY_MS),
            retire_grace: Duration::from_millis(DEFAULT_RETIRE_GRACE_MS),
        }
    }
}

/// 目录当前可观察的计数。
///
/// 每项都在目录锁内或条目锁内一次读取；它只用于诊断与测试，不参与准入判定。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LocalStats {
    /// 目录持有的键数。
    pub entries: usize,
    /// 处于 `Live` 的条目数。
    pub live: usize,
    /// 处于 `Closing` 的条目数。
    pub retiring: usize,
    /// 停止未确认、仍保留阻断的条目数。
    pub stop_unconfirmed: usize,
    /// 已分配的最后一个代次；0 表示还没有条目。
    pub generations: u64,
    /// 正持有条目租约的命令数。
    pub active_commands: usize,
    /// 正在等待旧代次关闭的命令数（初始化等待由执行者的门单独计量）。
    pub waiting_commands: usize,
    /// 正持有准入名额的键数（同一键的并发命令只计一次）。
    pub admission_active: usize,
    /// 正在准入队列中等待的键数。
    pub admission_waiting: usize,
    /// 空闲调度器中待触发的期限数（含已过期的旧条目）。
    pub armed_deadlines: usize,
}
