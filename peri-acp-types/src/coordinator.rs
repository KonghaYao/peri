//! 会话发布时按冻结的 `coordinator-v1` 和 builtin Board 准入激活。
//! 常规会话允许派发后让出，临时 print 会话需要在关闭前等待 Board 交付。
//! 所有权、租约和任务进度由工作区 Board 持有。

use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

/// 会话级模式开关（`Arc` 共享给命令、装配与中间件）。
#[derive(Debug)]
pub struct CoordinatorMode {
    active: AtomicBool,
    beta_enabled: AtomicBool,
    wait_for_board: AtomicBool,
    board_pending: watch::Sender<u32>,
}

impl CoordinatorMode {
    /// `beta_enabled` = 会话冻结的 `coordinator-v1` 值；裸构造不自动激活，
    /// 由会话发布点同时写入 `active`。
    #[must_use]
    pub fn new(beta_enabled: bool) -> Self {
        Self {
            active: AtomicBool::new(false),
            board_pending: watch::channel(0).0,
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

    /// 由宿主消费者在读取基线或收到变更后刷新，不随会话快照持久化。
    pub fn set_board_pending(&self, pending: bool) {
        self.set_board_count(u32::from(pending));
    }

    pub fn set_board_count(&self, count: u32) {
        self.board_pending.send_if_modified(|previous| {
            let changed = *previous != count;
            *previous = count;
            changed
        });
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
        mode.set_board_pending(true);
        assert!(mode.board_pending());
        assert!(!mode.is_active());
        assert!(!CoordinatorMode::new(true).board_pending());
        mode.set_active(true);
        assert_eq!(mode.board_wait_count(), 0);
        assert!(mode.board_wait_updates().is_none());
        mode.wait_for_board_delivery();
        let updates = mode.board_wait_updates().unwrap();
        mode.set_board_count(3);
        assert!(updates.has_changed().unwrap());
        assert_eq!(mode.board_wait_count(), 3);
        mode.set_board_pending(false);
        assert_eq!(mode.board_wait_count(), 0);
        assert!(!mode.board_pending());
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
