//! 会话级 Coordinator 模式状态（设计 §6）。
//!
//! 只承载「当前会话是否把工具面收缩到 Kanban / Agent / AskUserQuestion 与只读
//! skill 指令工具」这一内存事实；
//! 不持久化、不解释看板语义。`beta_enabled` 来自会话冻结的 `coordinator-v1` 值与显式
//! 槽位关闭集；会话发布时 `active` 与 `beta_enabled` 同源写入，没有用户命令开关。

use std::sync::atomic::{AtomicBool, Ordering};

/// 会话级模式开关（`Arc` 共享给命令、装配与中间件）。
#[derive(Debug)]
pub struct CoordinatorMode {
    active: AtomicBool,
    beta_enabled: AtomicBool,
}

impl CoordinatorMode {
    /// `beta_enabled` = 会话冻结的 `coordinator-v1` 值；裸构造不自动激活，
    /// 由会话发布点同时写入 `active`。
    #[must_use]
    pub fn new(beta_enabled: bool) -> Self {
        Self {
            active: AtomicBool::new(false),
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
    fn toggle_returns_new_state() {
        let mode = CoordinatorMode::new(true);
        assert!(mode.toggle());
        assert!(mode.is_active());
        assert!(!mode.toggle());
        assert!(!mode.is_active());
    }
}
