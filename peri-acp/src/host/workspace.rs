//! A session owns one verified execution environment and its resource lifetime.

#[path = "workspace_board.rs"]
mod board;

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

pub(crate) use session_environment::{configured_remote_workspace, workspace_is_remote};

pub(crate) use session_environment::resource_error;

pub(crate) use session_environment::BindingCheck;

pub(crate) use session_environment::validate_expected;

pub(crate) use session_environment::reassert_expected;

#[path = "workspace/session_environment.rs"]
mod session_environment;

pub(crate) fn workspace_error(error: impl Into<anyhow::Error>) -> AcpError {
    use crate::session::frozen_snapshot::FrozenSnapshotError;
    let error = error.into();
    let acp = AcpError::new(-32010, error.to_string());
    if matches!(
        error.downcast_ref::<FrozenSnapshotError>(),
        Some(FrozenSnapshotError::BoardBindingRequired)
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
    let board_enabled = crate::session::coordinator_beta_enabled(frozen);
    if let Err(error) = start_consumers(environment, frozen, board_enabled).await {
        // Undo the provisional registration. The caller owns environment shutdown
        // and decides whether to abandon a new thread or preserve existing history.
        if let Err(cleanup) = cfg.session_manager.close_session(session_id).await {
            tracing::error!(session_id, %cleanup, "unpublished session could not be closed");
        }
        return Err(error);
    }
    // Do not activate Coordinator until both the builtin and its consumer are ready.
    cfg.session_manager
        .set_coordinator_beta_enabled(session_id, board_enabled);
    Ok(())
}

async fn start_consumers(
    environment: Option<&Arc<SessionEnvironment>>,
    frozen: &crate::session::executor::FrozenSessionData,
    board_enabled: bool,
) -> Result<(), AcpError> {
    let Some(env) = environment else {
        return if board_enabled {
            Err(AcpError::new(
                -32010,
                "Coordinator requires a local Board consumer",
            ))
        } else {
            Ok(())
        };
    };
    let build = |progress, broker, profile| {
        crate::host::workflow_agent::create_session_executor(
            &env.cfg,
            &env.cwd,
            &env.session_id,
            frozen,
            progress,
            broker,
            profile,
        )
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
        let (progress, events) = tokio::sync::mpsc::unbounded_channel();
        let executor = build(
            Some(progress),
            None,
            peri_agent::agent::profile::ExecutionProfile::default(),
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
    if board_enabled {
        // Board contractor 作为父会话后台子运行展示在任务面板：事件必须回发父会话控制面。
        let executor = build(
            None,
            Some(env.interaction_router.clone()),
            crate::host::board_consumer::execution_profile(&env.cfg.controller),
        );
        let started = env
            .start_board_consumer(executor)
            .await
            .map_err(|error| AcpError::new(-32603, error))?;
        if !started {
            return Err(AcpError::new(
                -32010,
                "Coordinator Board consumer is unavailable",
            ));
        }
    }
    Ok(())
}
