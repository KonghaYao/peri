//! Registry 受管实例：手动查更与卸载（设计 §7）。

use std::time::Duration;

use peri_config::GlobalMcpServerChange;
use peri_middlewares::mcp::RegistryClient;
use serde_json::json;
use uuid::Uuid;

use crate::i18n;
use crate::kit::atoms::{ACP_CLIENT_HANDLE, MCP_SERVERS, McpServerSummary};
use crate::kit::panels::mcp::actions::current_scope;
use crate::kit::panels::mcp::notify;

pub(crate) fn dispatch_check_update(summary: &McpServerSummary) {
    let Some(registry) = summary.registry.clone() else {
        notify(i18n::tr("panel-mcp-registry-not-managed"));
        return;
    };
    let local_name = summary.name.clone();
    let installed_version = registry.version.clone();
    tokio::spawn(async move {
        let client = match RegistryClient::new(&registry.registry) {
            Ok(client) => client,
            Err(error) => {
                notify(i18n::tr_args(
                    "panel-mcp-registry-check-failed",
                    &[("detail".into(), error.to_string().into())],
                ));
                return;
            }
        };
        match client.latest_detail(&registry.name).await {
            Ok(detail) => {
                let latest = detail.response.server.version;
                if latest == installed_version {
                    notify(i18n::tr_args(
                        "panel-mcp-registry-up-to-date",
                        &[("version".into(), latest.into())],
                    ));
                } else {
                    notify(i18n::tr_args(
                        "panel-mcp-registry-update-available",
                        &[
                            ("name".into(), local_name.into()),
                            ("old".into(), installed_version.into()),
                            ("new".into(), latest.into()),
                        ],
                    ));
                }
            }
            Err(error) => {
                notify(i18n::tr_args(
                    "panel-mcp-registry-check-failed",
                    &[("detail".into(), error.to_string().into())],
                ));
            }
        }
    });
}

pub(crate) fn dispatch_uninstall(summary: &McpServerSummary) {
    if summary.registry.is_none() {
        notify(i18n::tr("panel-mcp-registry-not-managed"));
        return;
    }
    let name = summary.name.clone();
    let scope = current_scope();
    tokio::spawn(async move {
        let persist = persist_uninstall(&name);
        let apply = match &persist {
            Ok(()) => reconcile_remove(&name).await,
            Err(_) => Ok(()),
        };
        if scope != current_scope() {
            return;
        }
        match (persist, apply) {
            (Ok(()), Ok(())) => {
                notify(i18n::tr_args(
                    "panel-mcp-registry-uninstalled",
                    &[("name".into(), name.into())],
                ));
            }
            (Ok(()), Err(message)) => {
                notify(i18n::tr_args(
                    "panel-mcp-market-saved-apply-failed",
                    &[("detail".into(), message.into())],
                ));
            }
            (Err(message), _) if message.contains("Conflict") => {
                notify(i18n::tr_args(
                    "panel-mcp-market-conflict",
                    &[("detail".into(), message.into())],
                ));
            }
            (Err(message), _) => {
                notify(i18n::tr_args(
                    "panel-mcp-registry-uninstall-failed",
                    &[("detail".into(), message.into())],
                ));
            }
        }
    });
}

fn persist_uninstall(name: &str) -> Result<(), String> {
    let source = crate::kit::atoms::CONFIG_SOURCE_HANDLE
        .get()
        .ok_or_else(|| i18n::tr("panel-mcp-market-config-unavailable"))?;
    let revision = source
        .snapshot()
        .map(|snapshot| snapshot.revision())
        .ok_or_else(|| i18n::tr("panel-mcp-market-config-unavailable"))?;
    let change = GlobalMcpServerChange::Uninstall {
        name: name.to_string(),
    };
    source
        .apply_global_mcp_server(revision, &change)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

async fn reconcile_remove(name: &str) -> Result<(), String> {
    let client = ACP_CLIENT_HANDLE
        .get()
        .cloned()
        .filter(|client| client.supports_mcp_control())
        .ok_or_else(|| i18n::tr("panel-mcp-control-unavailable"))?;
    let identity = client
        .stable_session_identity()
        .ok_or_else(|| i18n::tr("panel-mcp-oauth-start-no-session"))?;
    let params = json!({
        "action": "reconcile",
        "sessionId": identity.0,
        "serverName": name,
        "operationId": Uuid::now_v7().to_string(),
        "target": { "kind": "remove" }
    });
    client
        .send_session_request_with_timeout(
            &identity,
            "peri/mcp/control",
            params,
            Duration::from_secs(60),
        )
        .await
        .map_err(|error| error.message)?;
    let _ = crate::kit::service_snapshot::refresh_mcp_projection(
        &client,
        &identity,
        crate::kit::atoms::BRIDGE_RESET_COUNTER.get(),
    )
    .await;
    // 投影刷新后本地列表可能仍短暂保留；用户可手动刷新。
    let _ = MCP_SERVERS;
    Ok(())
}
