//! 会话级 Coordinator 模式状态（设计 §6）。
//!
//! 只承载「当前会话是否把工具面收缩到 Kanban / Agent / AskUserQuestion 与只读
//! skill 指令工具」这一内存事实；
//! 不持久化、不解释看板语义。`beta_enabled` 来自会话冻结的 `kanban-v1` 值与显式
//! 槽位关闭集，决定 `/coordinator` 与命令投影是否可用；`active` 由用户命令切换，
//! 重启后归零。

use std::sync::atomic::{AtomicBool, Ordering};

/// 会话级模式开关（`Arc` 共享给命令、装配与中间件）。
#[derive(Debug)]
pub struct CoordinatorMode {
    active: AtomicBool,
    beta_enabled: AtomicBool,
}

impl CoordinatorMode {
    /// `beta_enabled` = 会话冻结的 `kanban-v1` 值；模式初始关闭。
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

    /// 由会话冻结值写入一次；命令与投影都读这一份，不各自解释 flag。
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
