//! Session 生命周期命令 handler：initialize / new / load / list /
//! close / delete / resume / fork / rename（自 requests.rs 拆出，请求分发见
//! `host/requests.rs`）。后台任务查询/取消在 [`session_tasks`]。

use std::collections::HashMap;
use std::sync::Arc;

use agent_client_protocol_schema::v2::{
    CloseSessionResponse, DeleteSessionResponse, ForkSessionResponse, ListSessionsResponse,
    NewSessionResponse, SessionId,
};
use peri_acp_types::session_resources::{
    FrozenSnapshotBytes, FrozenState, NewSessionDraft, NewSessionMeta, SessionInitialization,
};
use peri_acp_types::thread::CancelPolicy;
use peri_acp_types::workspace::{ResolvedWorkspace, SessionBinding};
use peri_acp_types::PeriCaps;
use serde_json::Value;
use tracing::{info, warn};

use super::super::notify;
use super::super::AcpServerConfig;
use super::super::SessionState;
use crate::dispatch;
use crate::dispatch::config_update;
use crate::transport::types::AcpError;

#[path = "session_restore.rs"]
pub(crate) mod restore;
#[path = "session_apps_capability.rs"]
mod session_apps_capability;
pub(crate) use restore::{
    assemble_for_recovery, handle_context, handle_fork_shared, handle_load, handle_load_shared,
    handle_metadata, handle_resume, handle_resume_shared, rollback_unused_restore_publication,
    RestorePublication,
};

#[cfg(test)]
pub(crate) use restore::{
    cleanup_unpublished_restore, publication_test_hook, rollback_restore_publication,
};

pub(super) use session_lifecycle_dispatch::create_session_workflow_chain;

pub(super) use session_lifecycle_dispatch::workflow_face_closed;

pub(super) use session_lifecycle_dispatch::attach_session_workflow;

pub(crate) fn handle_initialize(params: &Value, cfg: &AcpServerConfig) -> Result<Value, AcpError> {
    dispatch::validate_initialize(params)?;
    let peri_caps = super::session_caps::effective_peri_caps(cfg, params)?;

    // 暂存 caps，session/new 时 consume
    cfg.session_manager.set_pending_caps(peri_caps.clone());

    let apps = session_apps_capability::apps_capability(cfg);
    let mut resp = dispatch::build_initialize_response(&peri_caps, apps.as_ref());
    if params["capabilities"]["_meta"]["peri.extensions"] == true {
        resp["capabilities"]["_meta"]["peri.extensions"] = Value::Bool(true);
    }
    Ok(resp)
}

/// `initialize` 请求声明的 peri caps（唯一解析点）。
///
/// 两处消费同一份事实：会话级暂存（`set_pending_caps`，供会话能力投影）与
/// 连接级协商值（`ConnectionContext`，供按当前连接分流的判定）。
pub(crate) fn initialize_peri_caps(params: &Value) -> PeriCaps {
    PeriCaps::from_client_meta(&initialize_client_meta(params))
}

/// `initialize` 的 `capabilities._meta`；缺失或非对象时为空 map。
pub(crate) fn initialize_client_meta(params: &Value) -> serde_json::Map<String, Value> {
    params
        .get("capabilities")
        .and_then(|c| c.get("_meta"))
        .and_then(|m| m.as_object())
        .cloned()
        .unwrap_or_default()
}

pub(super) use session_lifecycle_dispatch::enabled_meta_sections;

#[path = "session_mcp_setup.rs"]
mod session_mcp_setup;

pub(crate) use session_lifecycle_dispatch::handle_new;

#[cfg(test)]
pub(crate) use session_lifecycle_dispatch::new_session_from_prepared;

#[cfg(test)]
pub(super) use session_lifecycle_dispatch::drain_and_abandon;

pub(crate) use session_lifecycle_dispatch::after_new_response;

pub(crate) use session_lifecycle_dispatch::handle_list;

#[path = "session_tasks.rs"]
mod session_tasks;
pub(crate) use session_tasks::{handle_bg_tasks, handle_cancel_bg_task};

#[path = "session_close.rs"]
mod close;
pub(super) use close::close_session;
pub(crate) use close::reclaim_orphan_recovered_child;

pub(crate) use session_lifecycle_dispatch::handle_close;

pub(crate) use session_lifecycle_dispatch::handle_delete;

pub(crate) use session_lifecycle_dispatch::handle_fork;

pub(super) use session_lifecycle_dispatch::prewarm_session_mcp_discovery;

#[path = "session_lifecycle/session_lifecycle_dispatch.rs"]
mod session_lifecycle_dispatch;
