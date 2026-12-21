//! Agent invocation, execution limits and progress events.
use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;

/// Node → Rust 请求（agent 回调）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunParams {
    pub run_id: String,
    pub agent_id: u64,
    pub prompt: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isolation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allowed_tools: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
}

/// AgentRunResult（对齐引擎 AgentRunResult）
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind")]
pub enum AgentRunResult {
    #[serde(rename = "ok")]
    Ok {
        output: Value, // string 或 object
        usage: Usage,
        #[serde(skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none", rename = "toolCount")]
        tool_count: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none", rename = "tokenCount")]
        token_count: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            rename = "durationMs"
        )]
        duration_ms: Option<u64>,
    },
    #[serde(rename = "skipped")]
    Skipped,
    #[serde(rename = "dead")]
    Dead {
        /// Independent of the first failure: unsettled resources must fence the run.
        #[serde(
            default,
            skip_serializing_if = "std::ops::Not::not",
            rename = "scopeCloseIncomplete"
        )]
        scope_close_incomplete: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
        /// Measured execution time for this attempt; `None` means not measured.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            rename = "durationMs"
        )]
        duration_ms: Option<u64>,
        /// Output tokens observed before the attempt died; `None` means not reported.
        #[serde(
            default,
            skip_serializing_if = "Option::is_none",
            rename = "tokenCount"
        )]
        token_count: Option<u64>,
    },
}

impl AgentRunResult {
    /// A completed assignment with unconfirmed resources must fence its run before retry.
    pub fn unsettled_scope_error(&self) -> Option<&str> {
        match self {
            Self::Dead {
                reason,
                detail,
                scope_close_incomplete,
                ..
            } if *scope_close_incomplete || reason.as_deref() == Some("scope-close-incomplete") => {
                Some(detail.as_deref().unwrap_or(
                    "Workflow agent scope did not close; resource settlement is unconfirmed",
                ))
            }
            _ => None,
        }
    }

    /// Preserve the first failure while independently propagating scope uncertainty.
    pub fn after_scope_close(self, closed: bool) -> Self {
        if closed {
            return self;
        }
        match self {
            Self::Dead {
                reason,
                detail,
                duration_ms,
                token_count,
                ..
            } => Self::Dead {
                reason,
                detail,
                scope_close_incomplete: true,
                duration_ms,
                token_count,
            },
            _ => Self::Dead {
                reason: Some("scope-close-incomplete".into()),
                detail: Some("Workflow agent scope did not close; outstanding resources are unconfirmed. Do not start dependent writes or verification.".into()),
                scope_close_incomplete: true,
                duration_ms: None,
                token_count: None,
            },
        }
    }

    /// 提取 agent 执行中的 tool call 次数（仅 Ok 变体有值）
    pub fn tool_count(&self) -> Option<u64> {
        match self {
            AgentRunResult::Ok { tool_count, .. } => *tool_count,
            _ => None,
        }
    }

    /// 提取 agent 执行中的 token 消耗（Ok 与带指标的 Dead 变体）
    pub fn token_count(&self) -> Option<u64> {
        match self {
            AgentRunResult::Ok { token_count, .. } | AgentRunResult::Dead { token_count, .. } => {
                *token_count
            }
            _ => None,
        }
    }

    /// 迭代上限耗尽：执行器用稳定 reason 编码上报，调用方不解析错误文案。
    #[must_use]
    pub fn iteration_limit_exhausted(&self) -> bool {
        matches!(
            self,
            AgentRunResult::Dead {
                reason: Some(reason),
                ..
            } if reason == AGENT_DEAD_REASON_MAX_ITERATIONS
        )
    }
}

/// 迭代上限耗尽的 dead reason（`AgentError::MaxIterationsExceeded` 的结构化投影）。
pub const AGENT_DEAD_REASON_MAX_ITERATIONS: &str = "max-iterations";

/// 单次 workflow agent 执行实际解析到的硬上限与用量。
///
/// 由执行器（peri-agent）在解析后按 `(run_id, agent_id)` 记录，宿主在结算时读取；
/// 只描述本次执行，不改变 resume 重放与限额策略。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentExecutionLimits {
    /// 实际解析后的迭代上限（不写死默认值：无 agentType 的回落值与定义 `max_turns` 各按解析结果）。
    pub iteration_limit: u64,
    pub iteration_limit_source: IterationLimitSource,
    /// 已用语义迭代数；执行未进入循环或未采集时为 `None`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub iterations_used: Option<u64>,
}

/// 有效迭代上限的来源。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IterationLimitSource {
    /// 未指定 agentType（或定义未给出正向 max_turns）：执行器回落的上限。
    Default,
    /// agent 定义的 `max_turns`（含 builtin coder 的默认值）。
    AgentDefinition,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    #[serde(rename = "outputTokens")]
    pub output_tokens: u64,
}

/// ProgressEvent（对齐引擎 ProgressEvent 8 种类型）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ProgressEvent {
    #[serde(rename = "run_started", rename_all = "camelCase")]
    RunStarted {
        run_id: String,
        workflow_name: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        meta: Option<Value>,
    },
    #[serde(rename = "phase_started", rename_all = "camelCase")]
    PhaseStarted { run_id: String, phase: String },
    #[serde(rename = "phase_done", rename_all = "camelCase")]
    PhaseDone { run_id: String, phase: String },
    #[serde(rename = "agent_started", rename_all = "camelCase")]
    AgentStarted {
        run_id: String,
        agent_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
    },
    #[serde(rename = "agent_progress", rename_all = "camelCase")]
    AgentProgress {
        run_id: String,
        agent_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        /// 有效/解析后的模型名（serde-optional：旧版事件无此字段 → None）。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model: Option<String>,
        /// 请求的模型档位（alias，如 sonnet/haiku；alias 解析成功才有值，
        /// 脚本传具体模型名时为 None）。TUI 面板优先显示档位而非解析后的模型名。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        model_tier: Option<String>,
        /// 进度事件可只更新模型；旧版引擎始终提供计数。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token_count: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tool_count: Option<u64>,
    },
    #[serde(rename = "agent_done", rename_all = "camelCase")]
    AgentDone {
        run_id: String,
        agent_id: u64,
        #[serde(skip_serializing_if = "Option::is_none")]
        label: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        phase: Option<String>,
        result: AgentRunResult,
    },
    #[serde(rename = "log", rename_all = "camelCase")]
    Log { run_id: String, message: String },
    #[serde(rename = "run_done", rename_all = "camelCase")]
    RunDone {
        run_id: String,
        status: String, // "completed" | "failed" | "killed"
        #[serde(skip_serializing_if = "Option::is_none")]
        return_value: Option<Value>,
        #[serde(skip_serializing_if = "Option::is_none")]
        error: Option<String>,
    },
}

impl ProgressEvent {
    #[must_use]
    pub fn run_id(&self) -> &str {
        match self {
            Self::RunStarted { run_id, .. }
            | Self::PhaseStarted { run_id, .. }
            | Self::PhaseDone { run_id, .. }
            | Self::AgentStarted { run_id, .. }
            | Self::AgentProgress { run_id, .. }
            | Self::AgentDone { run_id, .. }
            | Self::Log { run_id, .. }
            | Self::RunDone { run_id, .. } => run_id,
        }
    }
}

/// Per-phase agent count and token summary for notification formatting.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhaseSummary {
    pub name: String,
    pub agent_count: usize,
    pub token_count: u64,
    /// 相位**墙钟**毫秒（宿主收到 `PhaseStarted` → 收到 `PhaseDone` 的时长差）：
    /// 并行相位因此重合而非相加。无相位边界事件时为 `None`（resume 命中、引擎
    /// 未发相位事件、无 `phase()` 的 agent 归组）；生产者不得回落成相位内 agent
    /// 时长求和——那是另一维度的量，曾把并行相位读成「重叠 / 超长」
    /// （2026-10-11 issue 缺陷 3）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
}

// ─── progress 投影契约（自 peri-workflow/src/progress.rs 迁入）────────────
//
// `RunProgress`（含 `IndexMap` 字段）保留在 peri-workflow（契约层不引入
// indexmap 依赖），端口经 `runs_snapshot` 返回 JSON 透传。

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Running,
    Completed,
    Failed,
    Killed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkflowMeta {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub phases: Vec<MetaPhase>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MetaPhase {
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PhaseProgress {
    pub title: String,
    pub status: PhaseStatus,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PhaseStatus {
    Pending,
    Active,
    Done,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentProgress {
    pub agent_id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub phase: Option<String>,
    /// 有效/解析后的模型名（运行中由 AgentProgress.model 携带，完成时以
    /// AgentRunResult::Ok.model 为准；旧版快照无此字段 → None）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// 请求的模型档位（alias，如 sonnet/haiku；alias 解析成功才有值）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_tier: Option<String>,
    pub status: AgentStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<AgentRunResult>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    Pending,
    Running,
    Done,
    Dead,
    Skipped,
}

pub type BoardSessionCreated = Arc<dyn Fn(&str) -> Result<(), String> + Send + Sync>;

/// Host-only authority for a single cold Board turn. The durable thread
/// survives turns, while the execution guard and credentials never do.
#[derive(Clone)]
pub struct BoardWorker {
    pub original_parent_id: String,
    pub thread_id: String,
    pub task_id: String,
    pub resume: bool,
    pub guard: Arc<dyn Send + Sync>,
    pub progress: Arc<dyn Fn(&str) + Send + Sync>,
    pub on_created: BoardSessionCreated,
}

/// Agent 回调执行器 trait（由 peri-acp 实现）
#[async_trait]
pub trait AgentExecutor: Send + Sync {
    /// Bind the session task manager before any workflow agent is admitted.
    fn bind_execution_manager(
        &self,
        _manager: std::sync::Arc<dyn crate::tasks::TaskManager>,
    ) -> Result<(), String> {
        Ok(())
    }
    /// 执行单个 workflow agent，返回 AgentRunResult
    async fn execute(&self, params: AgentRunParams) -> AgentRunResult;

    /// 执行单个 workflow agent，并追加宿主协议工具。
    ///
    /// 额外工具不受 definition/allowedTools 过滤，只用于执行协议本身。
    async fn execute_with_tools(
        &self,
        params: AgentRunParams,
        _tools: Vec<Box<dyn crate::tools::BaseTool>>,
    ) -> AgentRunResult {
        self.execute(params).await
    }

    /// Board implementations must recover the same persisted worker on retry.
    /// Stateless test executors can use the existing tool-aware entry point.
    async fn execute_board(
        &self,
        params: AgentRunParams,
        tools: Vec<Box<dyn crate::tools::BaseTool>>,
        _worker: BoardWorker,
    ) -> AgentRunResult {
        self.execute_with_tools(params, tools).await
    }

    /// 本次执行实际解析到的硬上限与用量（宿主结算路径读取）。
    ///
    /// 默认未知：限额数值只由执行器在解析后给出，宿主不得自行推断或写死默认值。
    fn execution_limits(&self, _run_id: &str, _agent_id: u64) -> Option<AgentExecutionLimits> {
        None
    }

    /// run 结束时回收该 run 的执行事实（无状态实现无需覆盖）。
    fn forget_run(&self, _run_id: &str) {}
}
