use std::collections::HashMap;

use serde_json::{json, Value};

use super::super::{AcpServerConfig, SessionState};
use crate::transport::types::AcpError;

/// In-process idle probe. The caller has already cloned the session environment
/// and released the sessions lock. Never return job IDs or prompt text.
pub(super) async fn has_active_work(cfg: &AcpServerConfig, id: &str) -> Result<bool, AcpError> {
    // A session may disable cron even when the host drives ticks.
    if cfg.cron_scheduler.is_none() {
        return Ok(false);
    }
    let unavailable = || AcpError::new(-32603, "cron activity unavailable");
    let idle_epoch = || {
        let session = cfg
            .session_manager
            .get_session(id)
            .ok_or_else(unavailable)?;
        let bridge = session.cron_bridge.as_ref().ok_or_else(unavailable)?;
        Ok::<_, AcpError>(bridge.idle_epoch())
    };
    let Some(before) = idle_epoch()? else {
        return Ok(true);
    };
    let pool = cfg.mcp_pool.as_ref().ok_or_else(unavailable)?;
    // Read in delivery order: future firings, unacknowledged outbox, then
    // the continuation that owns the firing after the bridge acknowledges it.
    #[derive(serde::Deserialize)]
    struct Jobs {
        jobs: Vec<peri_acp_types::cron::CronTaskInfo>,
    }
    #[derive(serde::Deserialize)]
    struct Outbox {
        triggers: Vec<serde::de::IgnoredAny>,
    }
    let jobs = pool
        .read_instance_resource("cron", "cron://jobs")
        .await
        .map_err(|_| unavailable())?;
    let jobs: Jobs = serde_json::from_str(&jobs).map_err(|_| unavailable())?;
    if jobs
        .jobs
        .iter()
        .any(|job| job.enabled && job.next_fire.is_some())
    {
        return Ok(true);
    }
    let outbox = pool
        .read_instance_resource("cron", "cron://triggers")
        .await
        .map_err(|_| unavailable())?;
    let outbox: Outbox = serde_json::from_str(&outbox).map_err(|_| unavailable())?;
    Ok(!outbox.triggers.is_empty() || idle_epoch()? != Some(before))
}

pub(super) async fn handle(
    method: &str,
    params: &Value,
    sessions: &HashMap<String, SessionState>,
) -> Result<Value, AcpError> {
    let session_id = params
        .get("sessionId")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AcpError::new(-32602, "missing sessionId"))?;
    let session = sessions
        .get(session_id)
        .ok_or_else(|| AcpError::new(-32602, "session not found"))?;
    if session.closing {
        return Err(AcpError::new(-32602, "session is closing"));
    }
    let environment = session
        .environment
        .as_ref()
        .ok_or_else(|| AcpError::new(-32603, "session environment unavailable"))?;
    let workspace = super::super::workspace::validate_expected(
        &environment.cfg,
        session_id,
        Some(&session.cwd),
    )
    .await?;
    if workspace.cwd != std::path::Path::new(&session.cwd) {
        return Err(AcpError::new(
            -32602,
            "session cron workspace scope mismatch",
        ));
    }
    // This is an admission check only. Business data and mutations must cross
    // the session's MCP connection, including for in-process builtin servers.
    environment
        .cfg
        .cron_scheduler
        .as_ref()
        .ok_or_else(|| AcpError::new(-32601, "session cron capability unsupported"))?;
    let pool = environment
        .cfg
        .mcp_pool
        .as_ref()
        .ok_or_else(|| AcpError::new(-32603, "session MCP pool unavailable"))?;
    if method == "cron/list" {
        let text = pool
            .read_instance_resource("cron", "cron://jobs")
            .await
            .map_err(|error| AcpError::new(-32603, error))?;
        let result: Value = serde_json::from_str(&text).map_err(|error| {
            AcpError::new(-32603, format!("invalid cron jobs resource: {error}"))
        })?;
        if !result.get("jobs").is_some_and(Value::is_array) {
            return Err(AcpError::new(-32603, "cron jobs resource is missing jobs"));
        }
        return Ok(result);
    }
    let id = params
        .get("id")
        .and_then(Value::as_str)
        .filter(|id| !id.is_empty())
        .ok_or_else(|| AcpError::new(-32602, "missing cron id"))?;
    let tool = match method {
        "cron/toggle" => "cron_toggle",
        "cron/remove" => "cron_remove",
        _ => return Err(AcpError::new(-32601, "unknown cron method")),
    };
    pool.call_instance_tool("cron", tool, json!({"id": id}), None)
        .await
        .map_err(|error| AcpError::new(-32603, error))?;
    Ok(json!({"id": id, "success": true}))
}
