//! `session/fork` 的生产入口：源会话准备走短锁，fork 自身的 DB/资源 I/O 全部在锁外。
//!
//! 与 `session/resume` 的差异保留在这里：源会话身份、继承边界、目标新身份和响应语义都是
//! fork 自己的；共享的只是“确保源会话 live”的准备阶段。

use std::sync::Arc;

use serde_json::Value;

use super::super::ForkSessionResponse;
use super::super::SessionId;
use crate::dispatch;

use crate::host::notify;
use crate::host::prepared::PreparedSessionInputs;

use crate::host::workspace::SessionEnvironment;
use crate::host::AcpServerConfig;
use crate::host::SessionState;
use crate::host::SharedSessions;
use crate::transport::types::AcpError;

pub(crate) async fn handle_fork_shared(
    params: &Value,
    cfg: &AcpServerConfig,
    sessions: &SharedSessions,
    transport: &Arc<dyn crate::transport::AcpTransport>,
) -> Result<Value, AcpError> {
    let source_id = params
        .get("sessionId")
        .and_then(|v| v.as_str())
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?
        .to_owned();
    // 与 load/resume 共用准备；只有本请求 cold 发布 source 时才取得清理权。
    let super::shared_preparation::PreparedShared {
        publication: source_publication,
        ..
    } = super::shared_preparation::prepare_shared(
        params,
        cfg,
        sessions,
        super::RestoreContext::Immediate,
    )
    .await?;
    let source_setup: Result<_, AcpError> = async {
        let workspace = crate::host::workspace::reassert_expected(
            cfg,
            &source_id,
            params.get("cwd").and_then(Value::as_str),
        )
        .await?;
        let (execution_active, frozen_missing) = {
            let states = sessions.lock().await;
            let source = states
                .get(&source_id)
                .ok_or_else(|| AcpError::new(-32602, "Load the source session before forking"))?;
            (source.cancel_token.is_some(), source.frozen.is_none())
        };
        if execution_active
            || cfg
                .session_manager
                .get_session(&source_id)
                .is_some_and(|s| !s.active_agents.is_empty() || !s.task_manager.is_execution_idle())
        {
            return Err(AcpError::new(
                -32010,
                "Cannot fork while source execution is active",
            ));
        }
        if frozen_missing {
            return Err(AcpError::new(-32603, "Source frozen snapshot is missing"));
        }
        let cwd_owned = workspace
            .cwd
            .to_str()
            .ok_or_else(|| AcpError::new(-32602, "Execution directory is not UTF-8"))?
            .to_owned();
        let fork_source = dispatch::load_fork_source(&cfg.session_resources, &source_id)
            .await
            .map_err(crate::host::requests::session_lifecycle::session_lifecycle_dispatch::fork_source_error)?;
        let session_mcp_servers =
            crate::host::requests::session_lifecycle::session_mcp_setup::session_mcp_servers(
                params,
            )?;
        let mut prepared = PreparedSessionInputs::prepare_fork_with_servers(
            cfg,
            &cwd_owned,
            fork_source.frozen.as_str(),
            &session_mcp_servers,
        )?;
        prepared.workspace_root = Some(workspace.root.clone());
        prepared.session_mcp_servers = session_mcp_servers;
        let frozen_data = prepared
            .frozen
            .clone()
            .ok_or_else(|| AcpError::new(-32603, "Fork frozen snapshot is missing"))?;
        Ok((workspace, cwd_owned, fork_source, prepared, frozen_data))
    }
    .await;
    let (workspace, cwd_owned, fork_source, prepared, frozen_data) = match source_setup {
        Ok(prepared) => prepared,
        Err(error) => {
            return Err(super::shared_preparation::rollback_after_restore_error(
                cfg,
                sessions,
                source_publication.as_ref(),
                error,
            )
            .await)
        }
    };
    if let Some(publication) = source_publication.as_ref() {
        super::shared_preparation::rollback_restore_publication(cfg, sessions, publication).await?;
    }
    let cwd = cwd_owned.as_str();
    let (new_thread_id, published_payloads) = dispatch::fork_bound_session(
        &cfg.session_resources,
        &fork_source,
        &workspace,
        peri_time::now_utc_rfc3339(),
    )
    .await
    .map_err(
        crate::host::requests::session_lifecycle::session_lifecycle_dispatch::fork_source_error,
    )?;

    let identity = match crate::host::requests::session_lifecycle::restore::session_restore_dispatch::response_identity(cfg, &new_thread_id).await {
        Ok(identity) => identity,
        Err(error) => {
            cfg.session_resources
                .abandon_initialization(&new_thread_id)
                .await
                .map_err(crate::host::workspace::resource_error)?;
            return Err(error);
        }
    };
    let environment =
        match SessionEnvironment::assemble_prepared(cfg, &prepared, &new_thread_id).await {
            Ok(environment) => environment,
            Err(error) => {
                cfg.session_resources
                    .abandon_initialization(&new_thread_id)
                    .await
                    .map_err(crate::host::workspace::resource_error)?;
                return Err(error);
            }
        };
    let cfg = environment.as_ref().map(|env| &env.cfg).unwrap_or(cfg);
    let new_session_id = new_thread_id.clone();
    cfg.session_manager.ensure_session_with_task_manager(
        &new_session_id,
        cwd,
        environment.as_ref().map(|env| env.task_manager()),
    );
    cfg.session_manager.set_coordinator_beta_enabled(
        &new_session_id,
        crate::session::coordinator_beta_enabled(&frozen_data),
    );
    let caps = cfg.session_manager.ensure_session_caps(&new_session_id);

    let workflow_chain = if super::super::workflow_face_closed(&frozen_data) {
        None
    } else {
        Some(super::super::create_session_workflow_chain(
            cfg,
            cwd,
            &new_session_id,
            &frozen_data,
        ))
    };
    if let Some(environment) = &environment {
        environment.activate_restored().await;
    }
    if let Some(chain) = workflow_chain.as_ref() {
        if let Err(error) = super::super::attach_session_workflow(environment.as_ref(), chain).await
        {
            if let Some(environment) = &environment {
                if !environment.shutdown().await {
                    return Err(AcpError::new(
                        -32603,
                        "workflow runtime binding failed and the unpublished fork environment \
                         did not confirm shutdown",
                    ));
                }
            }
            cfg.session_resources
                .abandon_initialization(&new_thread_id)
                .await
                .map_err(crate::host::workspace::resource_error)?;
            return Err(error);
        }
    }

    let state = SessionState {
        session_id: new_session_id.clone(),
        thread_id: new_thread_id.clone(),
        cwd: cwd.to_string(),
        environment: environment.clone(),
        closing: false,
        close_in_flight: 0,
        context_ownership: crate::host::ContextOwnership::Resident,
        history_payloads: published_payloads,
        structure_version: 0,
        session_generation: crate::host::next_session_generation(),
        history_window: Default::default(),
        live_delivery: None,
        event_health: Default::default(),
        cancel_token: None,
        interaction_gate: crate::host::workspace_interaction::session_interaction_gate(
            environment.as_deref(),
        ),
        host_request_seq: Arc::new(std::sync::atomic::AtomicU64::new(0)),
        continuation_armed: false,
        continuation_epoch: 0,
        continuation_in_flight: false,
        continuation_mq_steering_pending: false,
        recovery_settlement_pending: false,
        view_only: false,
        frozen: Some(frozen_data),
        recall_items: Vec::new(),
        agent_pool: crate::session::agent_pool::AgentPool::new(),
        title: None,
        tags: Vec::new(),
    };
    let conflict = {
        let mut states = sessions.lock().await;
        if states.contains_key(&new_session_id) {
            Some(state)
        } else {
            states.insert(new_session_id.clone(), state);
            None
        }
    };
    if let Some(mut state) = conflict {
        super::shared_preparation::cleanup_unpublished_restore(
            cfg,
            &new_session_id,
            state.environment.take(),
        )
        .await;
        cfg.session_resources
            .abandon_initialization(&new_thread_id)
            .await
            .map_err(crate::host::workspace::resource_error)?;
        return Err(AcpError::new(
            -32010,
            "fork target became live concurrently; retry the fork",
        ));
    }

    tracing::info!(source = %source_id, new = %new_session_id, "Session forked");
    notify::send_available_commands_update(
        transport,
        &new_session_id,
        &caps,
        cfg.session_manager.command_registry_for(&new_session_id),
        cfg.stdio_command_filter,
    )
    .await;
    if let Some(mode) = cfg.session_manager.coordinator_mode_for(&new_session_id) {
        notify::send_coordinator_mode_event(transport, &new_session_id, &caps, mode.is_active())
            .await;
    }
    super::super::prewarm_session_mcp_discovery(cfg, &new_session_id);
    let resp = ForkSessionResponse::new(SessionId::new(new_session_id.clone()));
    crate::host::requests::session_lifecycle::restore::session_restore_dispatch::identity_response(
        serde_json::to_value(resp).map_err(crate::host::workspace::workspace_error)?,
        identity,
    )
}
