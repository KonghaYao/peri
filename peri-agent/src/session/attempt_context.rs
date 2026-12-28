//! 一次 Agent 执行的上下文。执行中的各个 ReAct step 共享同一个 AttemptId。

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tokio_util::sync::CancellationToken;

use peri_acp_types::identity::AttemptId;
pub use peri_acp_types::session::TurnId;

#[derive(Debug)]
pub struct AttemptContext {
    /// 仅用于 D1 legacy execution correlation，不作为事件身份。
    turn_id: TurnId,
    attempt_id: AttemptId,
    /// 当前 ReAct step（turn 内的循环迭代次数，AtomicUsize 支持 &self 自增）
    step: AtomicUsize,
    /// 工作目录（只读）
    pub cwd: Arc<str>,
    /// Cancel token（与 SessionConfig 共享）
    pub cancel_token: Arc<CancellationToken>,
    /// Turn 开始时间（用于耗时统计）
    pub started_at: Instant,
}

impl AttemptContext {
    /// 创建新 AttemptContext — turn 开始时调用
    #[must_use]
    pub fn new(cwd: Arc<str>, cancel_token: Arc<CancellationToken>) -> Self {
        Self::new_with_attempt_id(cwd, cancel_token, AttemptId::new())
    }

    #[must_use]
    pub fn new_with_attempt_id(
        cwd: Arc<str>,
        cancel_token: Arc<CancellationToken>,
        attempt_id: AttemptId,
    ) -> Self {
        Self {
            turn_id: TurnId::new(),
            attempt_id,
            step: AtomicUsize::new(0),
            cwd,
            cancel_token,
            started_at: peri_time::monotonic_now(),
        }
    }

    /// 当前 step（从 0 开始）
    #[must_use]
    pub fn current_step(&self) -> usize {
        self.step.load(Ordering::Relaxed)
    }

    #[must_use]
    pub fn execution_binding(&self) -> peri_acp_types::session::ExecutionBinding {
        peri_acp_types::session::ExecutionBinding {
            turn_id: self.turn_id,
            attempt_id: self.attempt_id.clone(),
        }
    }

    /// 遗留的 binding/cancel 关联值。
    #[must_use]
    pub fn turn_id(&self) -> TurnId {
        self.turn_id
    }

    #[must_use]
    pub fn attempt_id(&self) -> &AttemptId {
        &self.attempt_id
    }

    /// 推进 step，返回推进后的值
    pub fn advance_step(&self) -> usize {
        self.step.fetch_add(1, Ordering::Relaxed) + 1
    }

    /// 重置 step（一般不需要，仅测试或 rewind 用）
    pub fn reset_step(&self) {
        self.step.store(0, Ordering::Relaxed);
    }

    /// 是否已取消
    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.cancel_token.is_cancelled()
    }

    /// Turn 已耗时（秒）
    #[must_use]
    pub fn elapsed_secs(&self) -> f64 {
        self.started_at.elapsed().as_secs_f64()
    }

    /// 创建子 token（用于 turn 内的子任务取消，如单次工具调用）
    #[must_use]
    pub fn child_token(&self) -> CancellationToken {
        self.cancel_token.child_token()
    }
}

// ─── Tests ───────────────────────────────────────────────────────────────────

#[cfg(test)]
#[path = "turn_test.rs"]
mod tests;
