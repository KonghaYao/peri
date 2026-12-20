//! 会话发布时按冻结的 `coordinator-v1` 和 rs-board MCP 准入激活。
//! 常规会话允许派发后让出，临时 print 会话需要在关闭前等待 Board 交付。
//! 所有权、租约和任务进度由工作区 Board 持有。

use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

/// 会话级模式开关（`Arc` 共享给命令、装配与中间件）。
#[derive(Debug)]
pub struct CoordinatorMode {
    active: AtomicBool,
    beta_enabled: AtomicBool,
    wait_for_board: AtomicBool,
    board_pending: watch::Sender<u32>,
    board_tasks: Mutex<BTreeMap<String, u64>>,
}

impl CoordinatorMode {
    /// `beta_enabled` = 会话冻结的 `coordinator-v1` 值；裸构造不自动激活，
    /// 由会话发布点同时写入 `active`。
    #[must_use]
    pub fn new(beta_enabled: bool) -> Self {
        Self {
            active: AtomicBool::new(false),
            board_pending: watch::channel(0).0,
            board_tasks: Mutex::default(),
            wait_for_board: AtomicBool::new(false),
            beta_enabled: AtomicBool::new(beta_enabled),
        }
    }

    #[must_use]
    pub fn beta_enabled(&self) -> bool {
        self.beta_enabled.load(Ordering::SeqCst)
    }

    /// 由会话冻结值写入一次；beta 决定能力可用性，会话发布点按同值激活。
    pub fn set_beta_enabled(&self, enabled: bool) {
        self.beta_enabled.store(enabled, Ordering::SeqCst);
    }

    #[must_use]
    pub fn is_active(&self) -> bool {
        self.active.load(Ordering::SeqCst)
    }

    pub fn set_active(&self, active: bool) {
        self.active.store(active, Ordering::SeqCst);
    }

    /// Session-local notification interest. The Board remains authoritative
    /// for task state. A replayed write acknowledgement adds no second waiter.
    pub fn track_board_task(&self, task: &str, version: u64) {
        let mut tasks = self.board_tasks.lock();
        if let Some(latest) = tasks.get_mut(task) {
            *latest = (*latest).max(version);
        } else {
            tasks.insert(task.to_owned(), version);
            self.board_pending
                .send_replace(u32::try_from(tasks.len()).unwrap_or(u32::MAX));
        }
    }

    /// An older notification can race a successful unblock while the router
    /// awaits delivery. Keep interest in that newer version.
    pub fn forget_board_task(&self, task: &str, version: u64) {
        let mut tasks = self.board_tasks.lock();
        if tasks.get(task).is_some_and(|latest| *latest <= version) {
            tasks.remove(task);
            self.board_pending
                .send_replace(u32::try_from(tasks.len()).unwrap_or(u32::MAX));
        }
    }

    #[must_use]
    pub fn has_board_task(&self, task: &str) -> bool {
        self.board_task_version(task).is_some()
    }

    #[must_use]
    pub fn board_task_version(&self, task: &str) -> Option<u64> {
        self.board_tasks.lock().get(task).copied()
    }

    /// Round-robin reconciliation stays bounded even when many tasks are pending.
    /// The cursor may have been removed by a completion since the last page.
    #[must_use]
    pub fn board_task_page(&self, after: Option<&str>, limit: usize) -> Vec<String> {
        use std::ops::Bound::{Excluded, Unbounded};
        let tasks = self.board_tasks.lock();
        tasks
            .range::<str, _>((after.map_or(Unbounded, Excluded), Unbounded))
            .chain(tasks.iter())
            .take(limit.min(tasks.len()))
            .map(|(id, _)| id.clone())
            .collect()
    }

    #[must_use]
    pub fn board_pending(&self) -> bool {
        *self.board_pending.borrow() > 0
    }

    /// Only short-lived hosts whose session closes with the prompt opt in.
    pub fn wait_for_board_delivery(&self) {
        self.wait_for_board.store(true, Ordering::Release);
    }

    #[must_use]
    pub fn board_wait_count(&self) -> u32 {
        if self.is_active() && self.wait_for_board.load(Ordering::Acquire) {
            *self.board_pending.borrow()
        } else {
            0
        }
    }

    #[must_use]
    pub fn board_wait_updates(&self) -> Option<watch::Receiver<u32>> {
        (self.is_active() && self.wait_for_board.load(Ordering::Acquire))
            .then(|| self.board_pending.subscribe())
    }

    /// 返回切换后的状态。
    pub fn toggle(&self) -> bool {
        !self.active.fetch_xor(true, Ordering::SeqCst)
    }
}

#[cfg(test)]
mod tests {
    use super::CoordinatorMode;

    #[test]
    fn new_is_inactive_and_beta_is_explicit() {
        let mode = CoordinatorMode::new(false);
        assert!(!mode.is_active());
        assert!(!mode.beta_enabled());

        let mode = CoordinatorMode::new(true);
        assert!(mode.beta_enabled());
        assert!(!mode.is_active(), "初始化只设置 flag，不自动进入模式");
    }

    #[test]
    fn pending_work_is_session_local_and_independent_of_activation() {
        let mode = CoordinatorMode::new(true);
        assert!(!mode.board_pending());
        mode.track_board_task("17", 1);
        mode.track_board_task("17", 1);
        assert!(mode.has_board_task("17"));
        assert_eq!(mode.board_task_page(None, 4), ["17"]);
        assert!(mode.board_pending());
        assert!(!mode.is_active());
        assert!(!CoordinatorMode::new(true).board_pending());
        mode.set_active(true);
        assert_eq!(mode.board_wait_count(), 0);
        assert!(mode.board_wait_updates().is_none());
        mode.wait_for_board_delivery();
        let updates = mode.board_wait_updates().unwrap();
        mode.track_board_task("18", 1);
        mode.track_board_task("19", 1);
        assert!(updates.has_changed().unwrap());
        assert_eq!(mode.board_wait_count(), 3);
        for id in ["17", "18", "19", "19"] {
            mode.forget_board_task(id, 1);
        }
        assert_eq!(mode.board_wait_count(), 0);
        assert!(!mode.board_pending());
    }

    #[test]
    fn stale_delivery_and_replay_do_not_drop_a_reopened_task() {
        let mode = CoordinatorMode::new(true);
        mode.track_board_task("42", 1);
        mode.track_board_task("42", 7);
        mode.track_board_task("42", 1);
        mode.forget_board_task("42", 6);
        assert_eq!(mode.board_task_version("42"), Some(7));
        assert!(mode.board_pending());
        mode.forget_board_task("42", 9);
        assert!(!mode.board_pending());
    }

    #[test]
    fn repair_pages_wrap_without_repeating_and_survive_removed_cursors() {
        let mode = CoordinatorMode::new(true);
        for n in 10..=99 {
            mode.track_board_task(&n.to_string(), 1);
        }
        assert_eq!(mode.board_task_page(None, 3), ["10", "11", "12"]);
        mode.forget_board_task("12", 1);
        assert_eq!(mode.board_task_page(Some("12"), 3), ["13", "14", "15"]);
        assert_eq!(mode.board_task_page(Some("98"), 3), ["99", "10", "11"]);
        assert_eq!(mode.board_task_page(Some("98"), 100).len(), 89);
        assert!(mode.board_task_page(None, 0).is_empty());
    }

    #[test]
    fn toggle_returns_new_state() {
        let mode = CoordinatorMode::new(true);
        assert!(mode.toggle());
        assert!(mode.is_active());
        assert!(!mode.toggle());
        assert!(!mode.is_active());
    }
}
