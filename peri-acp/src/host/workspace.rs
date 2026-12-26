//! A session owns one verified execution environment and its resource lifetime.

#[cfg(test)]
#[path = "consumer_startup_test_hook.rs"]
pub(crate) mod consumer_startup_test_hook;

#[path = "workspace_workflow.rs"]
mod workflow;

use std::sync::Arc;

use super::{assemble, task_scope, AcpServerConfig};
use crate::transport::types::AcpError;
use peri_acp_types::ports::McpBuiltinWorkspaceState;
use peri_acp_types::session_resources::{BindingRecheck, SessionResourceError};
use peri_acp_types::thread::ThreadId;
use peri_acp_types::workspace::ResolvedWorkspace;

pub(crate) use session_environment::SessionEnvironment;

#[cfg(test)]
pub(crate) use session_environment::take_shutdown_observations;

pub(crate) use session_environment::frozen_runtime_env;

#[cfg(test)]
pub(crate) use session_environment::workspace_is_remote;

pub(crate) use session_environment::resource_error;

pub(crate) use session_environment::BindingCheck;

pub(crate) use session_environment::validate_expected;

pub(crate) use session_environment::reassert_expected;

#[path = "workspace/delegation_guard.rs"]
mod delegation_guard;

#[path = "workspace/session_environment.rs"]
mod session_environment;

impl SessionEnvironment {
    pub(crate) fn revoke_workspace_invocations(&self) {
        if let Some(invocation) = self.session_invocation.as_ref() {
            invocation.workspace_changed();
        }
    }
}

pub(crate) fn workspace_error(error: impl Into<anyhow::Error>) -> AcpError {
    use crate::session::frozen_snapshot::FrozenSnapshotError;
    let error = error.into();
    let acp = AcpError::new(-32010, error.to_string());
    if matches!(
        error.downcast_ref::<FrozenSnapshotError>(),
        Some(FrozenSnapshotError::RetiredExecutionMode)
    ) {
        return view_only_error("unavailable", acp);
    }
    acp
}

/// 只读/不可执行 store 的装配错误带上视图态标记。
///
/// `session/resume` 识别该标记后改为「历史与会话占用可展示、执行阻断」的
/// 只读视图生命周期，而不是把整次 load 变成错误（设计 §3）。
pub(crate) fn view_only_error(kind: &'static str, error: AcpError) -> AcpError {
    error.with_data(serde_json::json!({ "reason": "view_only", "kind": kind }))
}

/// Run after session registration and MCP activation, before publishing the
/// session. Loss of a required consumer aborts admission at every entry point.
pub(crate) async fn attach_consumers(
    cfg: &AcpServerConfig,
    session_id: &str,
    environment: Option<&Arc<SessionEnvironment>>,
    frozen: &crate::session::executor::FrozenSessionData,
) -> Result<(), AcpError> {
    if let Err(error) = start_consumers(environment, frozen).await {
        // Undo the provisional registration. The caller owns environment shutdown
        // and decides whether to abandon a new thread or preserve existing history.
        if let Err(cleanup) = cfg.session_manager.close_session(session_id).await {
            tracing::error!(session_id, %cleanup, "unpublished session could not be closed");
        }
        return Err(error);
    }
    Ok(())
}

async fn start_consumers(
    environment: Option<&Arc<SessionEnvironment>>,
    frozen: &crate::session::executor::FrozenSessionData,
) -> Result<(), AcpError> {
    #[cfg(test)]
    if let Some(outcome) = consumer_startup_test_hook::take_outcome() {
        return outcome.map_err(|error| AcpError::new(-32603, error));
    }
    let Some(env) = environment else {
        return Ok(());
    };
    if !peri_acp_types::builtin_mcp::closed_capability_names(
        frozen
            .meta_harness()
            .disabled_middlewares
            .iter()
            .map(String::as_str),
    )
    .contains("workflow")
    {
        let (wiring, events) = env.workflow_wiring();
        let executor = crate::host::workflow_agent::create_session_executor(
            &env.cfg,
            &env.cwd,
            &env.session_id,
            frozen,
            wiring,
        );
        let (notifications, _) = tokio::sync::broadcast::channel(32);
        let runtime = Arc::new(peri_mcp_workflow::WorkflowRuntime::new(
            Arc::clone(&executor),
            &env.cwd,
            notifications,
            Some(events),
        ));
        if matches!(
            env.bind_workflow_runtime(&runtime),
            Some(peri_mcp_workflow::BindOutcome::Conflict)
        ) {
            return Err(AcpError::new(
                -32603,
                "builtin workflow instance slot is already bound to a different runtime",
            ));
        }
        env.start_workflow_consumer(executor)
            .await
            .map_err(|error| AcpError::new(-32603, error))?;
    }
    Ok(())
}
