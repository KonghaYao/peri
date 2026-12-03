//! JSON-RPC 2.0 消息类型，对齐 spec 第 3 节 RPC 协议。
//!
//! 帧格式：newline-delimited JSON（每行一条消息，`\n` 分隔）。
//! stdout 传 JSON-RPC，stderr 留给 Node console.error。
//!
//! ⚠ 跨侧契约：本文件的 wire 字段（WorkflowStartParams / AgentRunParams 等）
//! 与 npm 侧 `npm-packages/@peri-workflow/src/types.ts` 保持同步，变更须两侧一致
//! （npm 侧文件顶部有对应注释）。

use serde::{Deserialize, Serialize};
use serde_json::Value;

// ─── Rust → Node 请求 ──────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowStartParams {
    pub run_id: String,
    pub script: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub args: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_total: Option<u64>, // 省略 = 无限
    pub max_concurrency: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limits: Option<WorkflowLimits>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_from_run_id: Option<String>,
    pub resume: Option<Vec<JournalEntry>>, // 非-null 时携带 journal entries
    /// 可回放的脚本工具调用前缀（resume 时携带；fresh run 省略）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_tools: Option<Vec<ToolJournalEntry>>,
    pub cwd: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_agents: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tool_calls: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_elapsed_ms: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowKillParams {
    pub run_id: String,
}

/// Structured settlement returned by `WorkflowKill` / runtime kill paths (#495).
///
/// `accepted` means this call stopped a live run and/or cancelled unsettled tasks.
/// Accepted is **not** the same as “all side effects have fully drained”.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KillSettlement {
    pub accepted: bool,
    /// Registry held a non-running archived record that was cleaned up.
    pub already_terminal: bool,
    /// No registry record and no tasks cancelled.
    pub not_found: bool,
    pub cancelled_task_ids: Vec<String>,
    /// Registry kill channel was signaled for a still-running **run** kill.
    /// Agent kill never sets this (engine pending-agent cancel ≠ registry).
    pub registry_signaled: bool,
    pub unknown_side_effects: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<u64>,
    pub message: String,
}

impl KillSettlement {
    #[must_use]
    pub fn accepted(&self) -> bool {
        self.accepted
    }
}

// ─── Agent 回调协议类型（3.0 批 2 波 1 迁入 peri-acp-types）──────────
//
// `AgentRunParams` / `AgentRunResult` / `Usage` / `ProgressEvent` 为协议纯类型，
// 已迁入契约层 `peri_acp_types::workflow`；本模块保留 re-export 保兼容
// （npm 侧 wire 字段契约不变，见文件头注释）。

pub use peri_acp_types::workflow::{
    AgentRunParams, AgentRunResult, AttemptDisposition, ProgressEvent, RecoveredAttempt, Usage,
    WorkflowAttempt, WorkflowToolErrorCode, WorkflowToolOutcome,
};

// ─── Agent 任务信道（P6：`agent/run` 请求/响应 → `agent/task` + `agent/result` 通知）──

/// Node → 宿主：agent 任务发布（通知；design §5.2 第 1 条）。
///
/// `taskId` 作用域 = 单次 run（所属 run 由 [`AgentRunParams::run_id`] 标识）；
/// 字段与 npm 侧 `types.ts::AgentTaskParams` 逐字段对齐（camelCase wire 命名）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTaskParams {
    pub task_id: String,
    #[serde(flatten)]
    pub params: AgentRunParams,
}

/// 宿主 → Node：agent 任务结果投递（通知；design §5.2 第 4 条）。
///
/// 投递契约（design §5.1）：任务结果先提交任务表，再投递本通知；Node 侧按 `taskId`
/// 去重、已结算的重复投递忽略——通知只是结算信号，不承担可靠投递。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResultParams {
    pub run_id: String,
    pub task_id: String,
    pub result: AgentRunResult,
}

// ─── 脚本工具调用信道（P7：`tool/task` + `tool/result` 通知）──────────────

/// Node → 宿主：脚本工具调用任务发布（通知；issue #407 阶段 1）。
///
/// `taskId` 作用域 = 单次 run；`toolName` 只接受 effective 名（宿主在会话可见
/// 视图内解析）。`arguments` 只做对象形状检查，schema 校验归 MCP 服务端。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolTaskParams {
    pub task_id: String,
    pub run_id: String,
    pub tool_name: String,
    /// 省略 = 空对象；数组 / `null` / 原始值在反序列化即拒绝（形状检查）。
    #[serde(default)]
    pub arguments: serde_json::Map<String, Value>,
    /// run 内脚本工具调用连续序号（从 0 起；重放前缀按它连续匹配）。
    pub tool_seq: u64,
    /// 该调用发生前已完成的 `agent()` 调用数（重放边界）。
    pub agent_seq: u64,
}

/// 宿主 → Node：脚本工具调用结果投递（通知）。
///
/// 投递契约与 `agent/result` 相同：先提交任务表，再投递本通知；Node 侧按
/// `taskId` 去重、已结算的重复投递忽略。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolResultParams {
    pub task_id: String,
    pub run_id: String,
    pub outcome: peri_acp_types::workflow::WorkflowToolOutcome,
}

/// 脚本工具调用 journal 条目（`tools.jsonl`；issue #407 阶段 2）。
///
/// `toolSeq` 是 run 内连续序号（从 0 起），`agentSeq` 是该调用发生前已完成的
/// `agent()` 调用数。回放前缀按文件顺序严格连续匹配，遇到首个不满足即停止。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolJournalEntry {
    pub tool_seq: u64,
    pub agent_seq: u64,
    pub task_id: String,
    pub tool_name: String,
    /// 调用参数（必须是对象；schema 校验归 MCP 服务端）。
    pub arguments: serde_json::Map<String, Value>,
    pub outcome: peri_acp_types::workflow::WorkflowToolOutcome,
}

/// Node → 宿主：回放的脚本工具调用（`tool/replayed` 通知；issue #407 阶段 2）。
///
/// Node 重放旧 run 的前缀时逐条上报；宿主把 entry 追加进当前 run 的
/// `tools.jsonl`，使下一次 resume 能继续沿用确定性前缀。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolReplayedParams {
    pub run_id: String,
    pub entry: ToolJournalEntry,
}

// ─── Journal ───────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JournalEntry {
    pub key: String,
    pub seq: u64,
    pub result: AgentRunResult,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attempt: Option<WorkflowAttempt>,
}

// ─── WorkflowDone ──────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkflowDoneParams {
    pub run_id: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub return_value: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

// ─── 通用 JSON-RPC 消息封装 ────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: Option<u64>,
    pub method: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcError {
    pub code: i32,
    pub message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

/// JSON-RPC error codes
pub const ERR_ABORTED: i32 = -32000;
pub const ERR_INTERNAL: i32 = -32603;
pub const ERR_INVALID_PARAMS: i32 = -32602;
pub const ERR_METHOD_NOT_FOUND: i32 = -32601;

#[cfg(test)]
#[path = "protocol_test.rs"]
mod tests;
