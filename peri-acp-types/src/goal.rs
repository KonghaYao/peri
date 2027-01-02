//! Goal Steering 契约（自 peri-agent 迁入；`peri-agent::goal` 保留 re-export）。
//!
//! 纯数据模型 + store/controller trait，无 ACP/middleware 依赖。
//! 并发状态机（`GoalState`）在 peri-acp `session::goal_state`。
//! BRIDGE 设计：`GoalController` / `GoalStateView` 是 peri-middlewares ↔ peri-acp
//! 的解耦 trait（避免循环依赖），事实源随契约归位到本层。

use std::collections::HashMap;
use std::sync::Arc;
use std::time::SystemTime;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};

// ─── model ─────────────────────────────────────────────────────────────────────

/// Goal 状态机
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GoalStatus {
    /// 活跃，continuation 可运行
    Active,
    /// Agent 宣告完成
    Complete,
    /// Agent 宣告阻塞（必须附带 reason）
    Blocked,
}

impl GoalStatus {
    /// 检查状态转换是否合法
    #[must_use]
    pub fn can_transition_to(&self, target: &GoalStatus) -> bool {
        use GoalStatus::*;
        match (self, target) {
            // 终态不可转换
            (Complete, _) | (Blocked, _) => false,
            // Active → Complete / Blocked
            (Active, Complete | Blocked) => true,
            (Active, Active) => false,
        }
    }

    /// 是否是终态（continuation 应停止）
    #[must_use]
    pub fn is_terminal(&self) -> bool {
        use GoalStatus::*;
        matches!(self, Complete | Blocked)
    }
}

impl std::fmt::Display for GoalStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use GoalStatus::*;
        match self {
            Active => write!(f, "active"),
            Complete => write!(f, "complete"),
            Blocked => write!(f, "blocked"),
        }
    }
}

/// 计费状态（累积增量）
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GoalAccounting {
    /// 已用 token（含 input + output - cache_read）
    pub tokens_used: u64,
    /// 已用时间（秒）
    pub time_used_seconds: u64,
    /// GoalMiddleware 主动触发的续跑次数
    #[serde(default)]
    pub continuation_count: u64,
}

/// Thread-level goal 事实数据（持久化）
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadGoal {
    /// 唯一标识（uuid v7）
    pub goal_id: String,
    /// 目标描述
    pub objective: String,
    /// 当前状态
    pub status: GoalStatus,
    /// Token 预算上限（None = 无上限）
    pub token_budget: Option<u64>,
    /// 阻塞原因（仅 Blocked 状态有值）
    pub blocked_reason: Option<String>,
    /// 计费状态
    pub accounting: GoalAccounting,
    /// 创建时间
    pub created_at: DateTime<Utc>,
    /// 最后更新时间
    pub updated_at: DateTime<Utc>,
}

impl ThreadGoal {
    /// Set creation/update fields from the supplied wall-clock value.
    /// The UUID v7 identity keeps its own monotonic generation sequence.
    pub fn new_at(objective: String, token_budget: Option<u64>, at: SystemTime) -> Self {
        let now = at.into();
        Self {
            goal_id: uuid::Uuid::now_v7().to_string(),
            objective,
            status: GoalStatus::Active,
            token_budget,
            blocked_reason: None,
            accounting: GoalAccounting::default(),
            created_at: now,
            updated_at: now,
        }
    }

    /// usage 百分比（0.0-1.0），budget=None 时返回 None
    pub fn usage_pct(&self) -> Option<f32> {
        self.token_budget
            .filter(|&b| b > 0)
            .map(|b| self.accounting.tokens_used as f32 / b as f32)
    }

    /// 为一次系统恢复尝试重新打开 blocked goal。
    ///
    /// `Blocked` 对公开状态机仍是终态（[`GoalStatus::can_transition_to`] 不变）；
    /// 只有会话级恢复调度器可以调用本方法，给 agent 一次处理瞬时阻断的机会。
    /// 非 `Blocked` 状态返回 false。
    pub fn reopen_for_recovery(&mut self, at: SystemTime) -> bool {
        if self.status != GoalStatus::Blocked {
            return false;
        }
        self.status = GoalStatus::Active;
        self.blocked_reason = None;
        self.updated_at = at.into();
        true
    }
}

// ─── store ─────────────────────────────────────────────────────────────────────

/// Goal 持久化存储 trait
#[async_trait]
pub trait GoalStore: Send + Sync {
    /// 保存（upsert）goal 到指定 thread
    async fn save(&self, thread_id: &str, goal: ThreadGoal) -> Result<(), GoalStoreError>;

    /// 加载指定 thread 的 goal，无 goal 返回 None
    async fn load(&self, thread_id: &str) -> Result<Option<ThreadGoal>, GoalStoreError>;

    /// 删除指定 thread 的 goal
    async fn delete(&self, thread_id: &str) -> Result<(), GoalStoreError>;
}

/// Store 错误类型
#[derive(Debug, thiserror::Error)]
pub enum GoalStoreError {
    #[error("存储 IO 错误: {0}")]
    Io(String),
    #[error("序列化错误: {0}")]
    Serde(String),
}

/// 纯内存实现（测试 + fallback）
#[derive(Default)]
pub struct InMemoryGoalStore {
    inner: Arc<RwLock<HashMap<String, ThreadGoal>>>,
}

impl InMemoryGoalStore {
    #[must_use]
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

#[async_trait]
impl GoalStore for InMemoryGoalStore {
    async fn save(&self, thread_id: &str, goal: ThreadGoal) -> Result<(), GoalStoreError> {
        self.inner.write().insert(thread_id.to_string(), goal);
        Ok(())
    }

    async fn load(&self, thread_id: &str) -> Result<Option<ThreadGoal>, GoalStoreError> {
        Ok(self.inner.read().get(thread_id).cloned())
    }

    async fn delete(&self, thread_id: &str) -> Result<(), GoalStoreError> {
        self.inner.write().remove(thread_id);
        Ok(())
    }
}

// ─── controller ────────────────────────────────────────────────────────────────

/// Per-block reminder interval in whole minutes, validated at the tool boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GoalRetryMinutes(u64);

impl GoalRetryMinutes {
    pub const MIN: u64 = 3;
    pub const MAX: u64 = 120;
    pub const DEFAULT: u64 = 15;

    #[must_use]
    pub fn get(self) -> u64 {
        self.0
    }
}

impl Default for GoalRetryMinutes {
    fn default() -> Self {
        Self(Self::DEFAULT)
    }
}

impl TryFrom<u64> for GoalRetryMinutes {
    type Error = String;

    fn try_from(value: u64) -> Result<Self, Self::Error> {
        if (Self::MIN..=Self::MAX).contains(&value) {
            Ok(Self(value))
        } else {
            Err(format!(
                "retry_after_minutes must be between {} and {} inclusive",
                Self::MIN,
                Self::MAX
            ))
        }
    }
}

/// Context for this blocked episode, carried to each scheduled wake.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoalBlockOptions {
    pub retry_after_minutes: GoalRetryMinutes,
    pub resume_hint: Option<String>,
}

/// Goal 读写控制器接口（供 Goal 工具和 GoalMiddleware 依赖注入）。
#[async_trait]
pub trait GoalController: Send + Sync {
    /// 创建 goal。如果 goal 已存在返回 Err。
    async fn create_goal(&self, objective: String) -> Result<(), String>;

    /// 声明完成。状态转换非法时返回 Err。
    async fn complete_goal(&self) -> Result<(), String>;

    /// 仅当当前 goal 的身份仍为 `expected_goal_id` 时完成。
    ///
    /// 默认实现退化为 [`Self::complete_goal`]，保持第三方/测试控制器可用；
    /// 该退化不具备身份校验，验证期间 goal 被替换后仍可能完成新 goal。
    /// 需要 race-proof 语义的实现（生产 `GoalState`）必须覆盖本方法，
    /// 在同一个写锁内完成身份比对与状态写入。
    async fn complete_goal_if_current(&self, _expected_goal_id: &str) -> Result<(), String> {
        self.complete_goal().await
    }

    /// 声明阻塞。reason 必填。状态转换非法时返回 Err。
    async fn block_goal(&self, reason: String) -> Result<(), String>;

    /// Block with a task-specific wake-up. Legacy controllers can handle a plain
    /// block; they must explicitly support custom options before advertising success.
    async fn block_goal_with_options(
        &self,
        reason: String,
        options: GoalBlockOptions,
    ) -> Result<(), String> {
        if options != GoalBlockOptions::default() {
            return Err("This goal controller does not support custom block reminders".into());
        }
        self.block_goal(reason).await
    }

    /// 清除当前 goal（释放 singleton 槽位，终态也可清除）。
    async fn clear_goal(&self) -> Result<(), String>;

    /// 记录一次 GoalMiddleware 主动接续。
    ///
    /// 默认 no-op 保持第三方/测试控制器兼容；持久化实现应原子更新计数。
    async fn increment_continuation(&self) -> Result<(), String> {
        Ok(())
    }

    /// 一次恢复轮次已成功运行，停止周期重试。
    ///
    /// 默认 no-op 保持第三方/测试控制器兼容。
    async fn acknowledge_recovery(&self) {}

    /// 模型明确拒绝继续时，停止 Active goal 的恢复周期，保留目标及其状态。
    /// 自行安排周期恢复的控制器需覆盖本方法。
    fn stop_active_recovery(&self) {}

    /// 一次可恢复的终态错误结束了当前 turn，但 goal 仍为 Active。
    ///
    /// `reason` 是稳定的短标签（如 `model_error` / `compact_failed`），
    /// 调度器据此安排下一轮恢复尝试。默认 no-op。
    async fn recover_after_error(&self, _reason: &str) {}

    /// 只读快照（get action + after_agent 判断用）
    fn snapshot(&self) -> GoalViewSnapshot;
}

/// GoalController 的补充视图（after_agent 只需判断 active）
pub fn is_active(snap: &GoalViewSnapshot) -> bool {
    snap.status == Some(GoalStatus::Active)
}

// ─── view ──────────────────────────────────────────────────────────────────────

/// 只读快照（与 GoalSnapshot 平行，但定义在契约层避免依赖）
#[derive(Debug, Clone, Default)]
pub struct GoalViewSnapshot {
    /// 当前 goal 的身份；`None` = 无 goal 或第三方控制器未提供
    pub goal_id: Option<String>,
    pub objective: Option<String>,
    pub status: Option<GoalStatus>,
    pub token_budget: Option<u64>,
    pub tokens_used: u64,
    pub time_used_seconds: u64,
    pub continuation_count: u64,
    pub blocked_reason: Option<String>,
    pub objective_just_updated: bool,
}

/// GoalState 的抽象视图（供 middleware 依赖注入）
pub trait GoalStateView: Send + Sync {
    /// 只读快照
    fn snapshot(&self) -> GoalViewSnapshot;

    /// 消费 objective_just_updated 标志
    fn consume_objective_updated(&self) -> bool;
}
