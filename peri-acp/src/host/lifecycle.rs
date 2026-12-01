//! Deployment retains its running host and any incomplete resource drain across cancellation.

use peri_acp_types::ports::McpTaskOwnerPort;
use peri_controller::langfuse::LangfuseShutdownReport;
use std::collections::HashMap;
use std::sync::Arc;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::connection::ConnectionContext;
use super::shutdown::ShutdownProgress;
use super::task_scope::HostTaskOwner;
use super::task_scope::HostTerminalShutdownReport;
use super::AcpServerConfig;
use super::PromptLocks;
use super::SharedSessions;

/// 资源排空的墙钟预算。
///
/// 各子阶段自身已有 5s/10s 上限；正常路径远低于此值。预算只约束「任务/会话/pool
/// 排空」，不覆盖其后的会话存储关闭（存储必须走自己的有界结清路径）。到期即报告
/// `Incomplete`，不把未完成的关闭伪装成成功。
const HOST_SHUTDOWN_BUDGET: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcpHostShutdownReport {
    Complete,
    Incomplete,
    TelemetryFailed(LangfuseShutdownReport),
    TaskFailed { cancelled: bool },
}

impl AcpHostShutdownReport {
    #[must_use]
    pub fn is_complete(&self) -> bool {
        matches!(self, Self::Complete)
    }
}

/// Owns the actual host task. Call shutdown after closing client admission/transport.
/// Cancelling a waiter retains the task; Incomplete retains the resource context for retry.
pub struct AcpHostHandle {
    vault_sessions: Option<SharedSessions>,
    task: Option<JoinHandle<ExitRound>>,
    retry: Option<HostExitContext>,
    terminal: Option<AcpHostShutdownReport>,
}

pub fn spawn_acp_server(
    transport: Arc<dyn crate::transport::AcpTransport>,
    cfg: AcpServerConfig,
) -> AcpHostHandle {
    spawn_with_sessions(
        transport,
        cfg,
        Arc::new(tokio::sync::Mutex::new(HashMap::new())),
    )
}

pub(super) fn spawn_with_sessions(
    transport: Arc<dyn crate::transport::AcpTransport>,
    cfg: AcpServerConfig,
    sessions: SharedSessions,
) -> AcpHostHandle {
    AcpHostHandle {
        vault_sessions: cfg.vault_workspace.as_ref().map(|_| Arc::clone(&sessions)),
        task: Some(tokio::spawn(async move {
            crate::host::acp_server_config::run_acp_server_inner(transport, cfg, sessions)
                .await
                .finish()
                .await
        })),
        retry: None,
        terminal: None,
    }
}

impl AcpHostHandle {
    /// 只接受已发布、可执行且绑定当前私有 connector 的根会话。
    pub async fn await_vault_workspace(&self, root_id: &str) -> std::io::Result<()> {
        let unavailable = || std::io::Error::other("Vault workspace is not available");
        let sessions = self.vault_sessions.as_ref().ok_or_else(unavailable)?;
        let environment = sessions
            .lock()
            .await
            .get(root_id)
            .filter(|state| !state.closing && !state.is_view_only() && state.thread_id == root_id)
            .and_then(|state| state.environment.clone())
            .ok_or_else(unavailable)?;
        environment.await_vault_workspace(root_id).await
    }

    /// Wait for real host/resource/telemetry completion; repeated terminal observations are stable.
    ///
    /// 未收敛的报告（`Incomplete` 与仍持任务/清理 owner 的遥测 `Pending`）保留原上下文，
    /// 下一次调用重新执行同一 `finish`；只有真实终态才被缓存并稳定重放。
    pub async fn shutdown(&mut self) -> AcpHostShutdownReport {
        if let Some(report) = &self.terminal {
            return report.clone();
        }
        if self.task.is_none() {
            let context = self
                .retry
                .take()
                .expect("incomplete host must retain its context");
            self.task = Some(tokio::spawn(context.finish()));
        }
        // Await by reference. Cancellation cannot detach the host or drop its resource context.
        let result = self
            .task
            .as_mut()
            .expect("host task must be retained")
            .await;
        self.task.take();
        match result {
            Ok(ExitRound { context, report }) => {
                if retains_context(&report) {
                    self.retry = Some(context);
                } else {
                    self.terminal = Some(report.clone());
                }
                report
            }
            Err(error) => {
                let report = AcpHostShutdownReport::TaskFailed {
                    cancelled: error.is_cancelled(),
                };
                self.terminal = Some(report.clone());
                report
            }
        }
    }
}

/// 关闭报告是否仍持本地 owner、必须保留上下文重入（契约 §3.6）。
///
/// 遥测侧由 [`LangfuseShutdownReport::retains_ownership`] 判定：仍持任务/清理 owner 的
/// `Pending` 不得被缓存为终态，只有已完成移交、无本地任务与清理 owner 的
/// `PersistedPending` 才能缓存终态；其余遥测终态规则不变。
fn retains_context(report: &AcpHostShutdownReport) -> bool {
    match report {
        AcpHostShutdownReport::Incomplete => true,
        AcpHostShutdownReport::TelemetryFailed(report) => report.retains_ownership(),
        _ => false,
    }
}

impl Drop for AcpHostHandle {
    fn drop(&mut self) {
        // Explicit shutdown owns the drain guarantee. Dropping the deployment
        // must still cancel its host loop rather than leave a detached server.
        if let Some(task) = self.task.as_ref() {
            task.abort();
        }
    }
}

pub(super) struct HostExitContext {
    pub(super) task_owner: HostTaskOwner,
    pub(super) mcp_task_owner: Box<dyn McpTaskOwnerPort>,
    pub(super) cfg: Arc<AcpServerConfig>,
    pub(super) sessions: SharedSessions,
    pub(super) prompt_locks: PromptLocks,
    pub(super) cont_tx: Option<
        Arc<tokio::sync::mpsc::UnboundedSender<crate::session::executor::ContinuationRequest>>,
    >,
    pub(super) connection: Arc<tokio::sync::Mutex<ConnectionContext>>,
    pub(super) connection_cancellation: CancellationToken,
    pub(super) closing_sessions:
        std::collections::BTreeMap<String, Arc<crate::session::AcpSession>>,
}

struct ExitRound {
    context: HostExitContext,
    report: AcpHostShutdownReport,
}

impl HostExitContext {
    /// 会话任务排空之后关闭会话存储：这是唯一持有部署关闭权的时点。
    ///
    /// 唯一例外是 `finish` 的预算到期分支：退出已决定，存储也必须显式关闭一次
    /// （端口自己先停写并有界结清在途写入），而不是把数据面留给进程退出。
    ///
    /// 返回 `Err(())` 表示关闭**未确认**（在途写入未结清、未决持久化仍在，或取消）。
    /// 事实已在实现内部判定并记录，这里只按未完成上报——不重试、不把未确认当成功；
    /// 部署保留上下文，重复关闭会重新做一遍真实检查。
    async fn shutdown_session_store(&self) -> Result<(), ()> {
        let Some(shutdown) = self.cfg.session_store_shutdown.as_ref() else {
            // 未注入关闭权（会话级装配或测试宿主）：这里没有部署存储可关闭。
            return Ok(());
        };
        shutdown.shutdown().await.map_err(|error| {
            tracing::warn!(
                kind = ?error.kind(),
                "session store close was not confirmed; deployment retained for retry"
            );
        })
    }

    async fn finish(mut self) -> ExitRound {
        let progress = ShutdownProgress::new();
        let budgeted = peri_time::timeout(
            HOST_SHUTDOWN_BUDGET,
            super::shutdown::shutdown_host(
                &mut self.task_owner,
                self.mcp_task_owner.as_mut(),
                &self.cfg,
                &self.sessions,
                &self.prompt_locks,
                &mut self.cont_tx,
                &self.connection,
                &self.connection_cancellation,
                &mut self.closing_sessions,
                &progress,
            ),
        )
        .await;
        let resources = match budgeted {
            Ok(report) => Some(report),
            Err(_) => {
                // 预算短于 host owner 的 cooperative grace：不在这里显式 abort，
                // 非协作任务会在每轮重试里重新等满 grace，永远进不到 abort 阶段。
                self.task_owner.abort_pending();
                progress.warn_budget_expired();
                None
            }
        };
        let report = match resources {
            Some(HostTerminalShutdownReport::Incomplete { .. }) => {
                AcpHostShutdownReport::Incomplete
            }
            // 排空完成才轮得到部署关闭：还有任何未完成的任务时保留存储原样。
            Some(HostTerminalShutdownReport::Complete { .. }) => {
                if self.shutdown_session_store().await.is_err() {
                    AcpHostShutdownReport::Incomplete
                } else if let Some(owner) = self.cfg.langfuse_shutdown_owner.as_ref() {
                    match owner.shutdown().await {
                        LangfuseShutdownReport::Complete => AcpHostShutdownReport::Complete,
                        report => AcpHostShutdownReport::TelemetryFailed(report),
                    }
                } else {
                    AcpHostShutdownReport::Complete
                }
            }
            // 预算到期：资源排空未确认，但退出已决定。会话存储仍走一次显式关闭
            // （端口自己先停写并有界结清在途写入），报告保持 Incomplete——不把
            // 预算超时伪装成 Complete，也不跳过存储关闭。
            None => {
                tracing::warn!(
                    "ACP host shutdown budget expired; closing session store before reporting Incomplete"
                );
                if self.shutdown_session_store().await.is_err() {
                    tracing::warn!(
                        "session store close was not confirmed after shutdown budget expiry"
                    );
                }
                AcpHostShutdownReport::Incomplete
            }
        };
        if !report.is_complete() {
            tracing::warn!(?report, "ACP deployment shutdown incomplete or failed");
        }
        ExitRound {
            context: self,
            report,
        }
    }
}
