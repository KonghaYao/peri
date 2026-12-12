//! Registry 受管实例：手动查更与卸载（设计 §7）。

use std::time::Duration;

use peri_config::GlobalMcpServerChange;
use peri_middlewares::mcp::RegistryClient;
use serde_json::json;
use uuid::Uuid;

use crate::config::SaveEffectiveError;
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
        let persist = persist_change(&GlobalMcpServerChange::Uninstall { name: name.clone() });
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
            (Err(error), _) => notify(persist_failure(
                &error,
                "panel-mcp-registry-uninstall-failed",
            )),
        }
    });
}

/// 安装和卸载沿用同一个 revision 提交入口。配置层在改写 JSON 前复核名称。
pub(super) fn persist_change(change: &GlobalMcpServerChange) -> Result<(), SaveEffectiveError> {
    let source = crate::kit::atoms::CONFIG_SOURCE_HANDLE
        .get()
        .ok_or(SaveEffectiveError::SourceUnavailable)?;
    let revision = source
        .snapshot()
        .map(|snapshot| snapshot.revision())
        .ok_or(SaveEffectiveError::SourceUnavailable)?;
    source.apply_global_mcp_server(revision, change)?;
    Ok(())
}

fn registry_conflict(error: &SaveEffectiveError) -> bool {
    use peri_config::{ConfigurationError, settings::SettingsError};
    error.is_conflict()
        || matches!(
            error,
            SaveEffectiveError::Settings(SettingsError::Resolution(
                ConfigurationError::InvalidInput { cause, .. }
            )) if cause.downcast_ref::<std::io::Error>().is_some_and(|e| e.kind() == std::io::ErrorKind::AlreadyExists)
        )
}

pub(super) fn persist_failure(error: &SaveEffectiveError, fallback: &str) -> String {
    let detail = match error {
        SaveEffectiveError::SourceUnavailable => i18n::tr("panel-mcp-market-config-unavailable"),
        _ => error.to_string(),
    };
    let key = if registry_conflict(error) {
        "panel-mcp-market-conflict"
    } else {
        fallback
    };
    i18n::tr_args(key, &[("detail".into(), detail.into())])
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

#[cfg(test)]
mod tests {
    use super::*;
    use peri_config::{ConfigurationError, SourceIdentity, settings::SettingsError};

    #[test]
    fn registry_conflicts_do_not_depend_on_english_error_text() {
        let settings = |error| SaveEffectiveError::Settings(SettingsError::Resolution(error));
        assert!(registry_conflict(&settings(ConfigurationError::Conflict)));
        let invalid = |kind, text| {
            settings(ConfigurationError::InvalidInput {
                source_identity: SourceIdentity::GlobalFile,
                domain: "config.mcpServers",
                cause: Box::new(std::io::Error::new(kind, text)),
            })
        };
        assert!(registry_conflict(&invalid(
            std::io::ErrorKind::AlreadyExists,
            "重名"
        )));
        assert!(!registry_conflict(&invalid(
            std::io::ErrorKind::InvalidInput,
            "Conflict"
        )));
    }
}
