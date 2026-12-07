//! 可选当前会话 reconcile（设计 §8 / §10.2）。
//!
//! 独立 CLI 默认无连接宿主：持久化成功后明确报告下次启动或连接会话后再应用。

use async_trait::async_trait;
use peri_acp_types::plugin::McpServerConfig;

/// 安装/卸载后的运行时应用结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuntimeApplyReport {
    /// 无连接宿主：配置已写入，运行时未应用。
    Deferred {
        reason: String,
    },
    /// 已向连接宿主提交 reconcile。
    Applied {
        detail: String,
    },
    /// 宿主应用失败（配置仍已保存）。
    ApplyFailed {
        detail: String,
    },
}

impl RuntimeApplyReport {
    pub fn render(&self) -> String {
        match self {
            Self::Deferred { reason } => {
                format!(
                    "runtime: deferred — {reason}. Changes apply on next Peri start or when a session host is connected."
                )
            }
            Self::Applied { detail } => format!("runtime: applied — {detail}"),
            Self::ApplyFailed { detail } => {
                format!(
                    "runtime: saved but apply failed — {detail}. Retry from a connected session or restart Peri."
                )
            }
        }
    }
}

/// 当前会话协调端口；CLI 与测试可注入。
#[async_trait]
pub trait SessionRuntime: Send + Sync {
    fn is_connected(&self) -> bool;

    async fn reconcile_upsert(
        &self,
        local_name: &str,
        operation_id: &str,
        config: &McpServerConfig,
        project_shadowed: bool,
    ) -> Result<String, String>;

    async fn reconcile_remove(
        &self,
        local_name: &str,
        operation_id: &str,
    ) -> Result<String, String>;
}

/// 默认：无连接宿主。
#[derive(Debug, Default, Clone, Copy)]
pub struct DisconnectedRuntime;

#[async_trait]
impl SessionRuntime for DisconnectedRuntime {
    fn is_connected(&self) -> bool {
        false
    }

    async fn reconcile_upsert(
        &self,
        _local_name: &str,
        _operation_id: &str,
        _config: &McpServerConfig,
        _project_shadowed: bool,
    ) -> Result<String, String> {
        Err("no connected session host".into())
    }

    async fn reconcile_remove(
        &self,
        _local_name: &str,
        _operation_id: &str,
    ) -> Result<String, String> {
        Err("no connected session host".into())
    }
}

pub async fn apply_upsert(
    runtime: &dyn SessionRuntime,
    local_name: &str,
    operation_id: &str,
    config: &McpServerConfig,
    project_shadowed: bool,
) -> RuntimeApplyReport {
    if !runtime.is_connected() {
        return RuntimeApplyReport::Deferred {
            reason: "no live session host connected".into(),
        };
    }
    match runtime
        .reconcile_upsert(local_name, operation_id, config, project_shadowed)
        .await
    {
        Ok(detail) => RuntimeApplyReport::Applied { detail },
        Err(detail) => RuntimeApplyReport::ApplyFailed { detail },
    }
}

pub async fn apply_remove(
    runtime: &dyn SessionRuntime,
    local_name: &str,
    operation_id: &str,
) -> RuntimeApplyReport {
    if !runtime.is_connected() {
        return RuntimeApplyReport::Deferred {
            reason: "no live session host connected".into(),
        };
    }
    match runtime.reconcile_remove(local_name, operation_id).await {
        Ok(detail) => RuntimeApplyReport::Applied { detail },
        Err(detail) => RuntimeApplyReport::ApplyFailed { detail },
    }
}
