//! 生命周期对外投影与预留条目（不含并发状态机）。

use std::path::Path;

use chrono::{DateTime, SecondsFormat, Utc};
use serde::Serialize;

use crate::bindings::{derive_sandbox_id, workspace_path, Binding};
use crate::errors::{ErrorCode, SwarmError};

/// 管理面与 `describe` 共用的对外状态；`stopping` 不对外。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SandboxState {
    /// 已分配身份，从未启动。
    Reserved,
    /// 正在启动。
    Starting,
    /// 运行中。
    Ready,
    /// 有 `runId` 的历史绑定，当前未运行。
    Stopped,
    /// 启动或停止失败。
    Failed,
}

/// 失败摘要：只有启动/停止/持久化失败才写入。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SandboxFailure {
    /// 稳定错误码。
    pub code: String,
    /// 诊断消息。
    pub message: String,
}

/// 一个环境的对外投影（不含 origin；`mcpUrl` 由管理面按请求 origin 拼）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SandboxDescription {
    /// 调用方的逻辑环境 id。
    pub logical_env_id: String,
    /// `sbx_` 身份。
    pub sandbox_id: String,
    /// 对外状态。
    pub state: SandboxState,
    /// 最近一次运行的 run id。
    pub run_id: Option<String>,
    /// `<root>/<sandboxId>/workspace`。
    pub workspace_path: String,
    /// RFC3339 毫秒时间戳。
    pub last_used_at: String,
    /// 最近一次失败摘要。
    pub last_error: Option<SandboxFailure>,
}

/// `DELETE` 的语义结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CloseOutcome {
    /// 是否存在环境条目（运行、预留或绑定）。
    pub found: bool,
    /// 是否真的关闭了一个运行中的实例。
    pub closed: bool,
    /// 是否删除了数据与绑定。
    pub deleted_data: bool,
}

/// 一次 idle 扫描的结果。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SwarmIdleSweepResult {
    /// 已回收的环境。
    pub reclaimed: Vec<String>,
    /// 越过阈值但因在途请求/任务而保留的环境。
    pub in_flight: Vec<String>,
}

/// 内存中的预留条目；只有 `reserved|starting|failed` 会出现在这里。
#[derive(Debug, Clone)]
pub(crate) struct Reservation {
    pub(crate) sandbox_id: String,
    pub(crate) workspace_path: String,
    pub(crate) last_run_id: Option<String>,
    pub(crate) state: SandboxState,
    pub(crate) last_used_at: DateTime<Utc>,
    pub(crate) last_error: Option<SandboxFailure>,
}

impl Reservation {
    pub(crate) fn new(
        logical_env_id: &str,
        binding: Option<&Binding>,
        root: &Path,
        now: DateTime<Utc>,
    ) -> Result<Self, SwarmError> {
        let sandbox_id = match binding {
            Some(binding) => {
                // Bun 的 `startEntry` 只传 sandboxId/sandboxesRoot，workspace 始终由
                // root+id 派生；绑定里的路径绝不用于启动。这里先校验它与派生路径
                // 指向同一位置（兼容 Bun 写入的未 realpath 根），再使用派生路径。
                let expected = workspace_path(root, &binding.sandbox_id)?;
                if !crate::paths::same_resolved_path(
                    Path::new(&binding.workspace_path),
                    Path::new(&expected),
                ) {
                    tracing::warn!(
                        event = "swarm_binding_workspace_mismatch",
                        logical_env_id = %logical_env_id,
                        sandbox_id = %binding.sandbox_id,
                        workspace_path = %binding.workspace_path,
                        "binding workspacePath is not the managed workspace for this sandbox"
                    );
                    return Err(SwarmError::new(
                        ErrorCode::BindingsInvalid,
                        format!(
                            "binding workspacePath is not the managed workspace for {}: {}",
                            binding.sandbox_id, binding.workspace_path
                        ),
                    ));
                }
                binding.sandbox_id.clone()
            }
            None => derive_sandbox_id(logical_env_id),
        };
        let workspace_path = workspace_path(root, &sandbox_id)?;
        Ok(Self {
            sandbox_id,
            workspace_path,
            last_run_id: None,
            state: SandboxState::Reserved,
            last_used_at: now,
            last_error: None,
        })
    }

    pub(crate) fn description(&self, logical_env_id: &str) -> SandboxDescription {
        SandboxDescription {
            logical_env_id: logical_env_id.to_owned(),
            sandbox_id: self.sandbox_id.clone(),
            state: self.state,
            run_id: self.last_run_id.clone(),
            workspace_path: self.workspace_path.clone(),
            last_used_at: format_timestamp(self.last_used_at),
            last_error: self.last_error.clone(),
        }
    }
}

pub(crate) fn binding_description(logical_env_id: &str, binding: &Binding) -> SandboxDescription {
    SandboxDescription {
        logical_env_id: logical_env_id.to_owned(),
        sandbox_id: binding.sandbox_id.clone(),
        state: if binding.last_run_id.is_some() {
            SandboxState::Stopped
        } else {
            SandboxState::Reserved
        },
        run_id: binding.last_run_id.clone(),
        workspace_path: binding.workspace_path.clone(),
        last_used_at: binding.last_used_at.clone(),
        last_error: None,
    }
}

pub(crate) fn format_timestamp(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(SecondsFormat::Millis, true)
}
