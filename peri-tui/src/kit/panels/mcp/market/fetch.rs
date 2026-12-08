//! Market 网络与安装提交：只在用户浏览 / 确认时触发。

use std::time::Duration;

use peri_acp_types::plugin::ConfigSource;
use peri_config::{GlobalMcpServerChange, validate_global_mcp_instance_name};
use peri_middlewares::mcp::{
    RegistryClient, RegistryClientError, RegistryLifecycleStatus, convert_server_detail,
};
use ratatui_kit::prelude::State;
use serde_json::json;
use uuid::Uuid;

use super::state::{MarketDetail, MarketFetchStatus, MarketListItem, MarketState};
use crate::application::operations::OperationTicket;
use crate::i18n;
use crate::kit::atoms::{ACP_CLIENT_HANDLE, MCP_SERVERS};
use crate::kit::panels::mcp::actions::current_scope;

const SHORT_SEARCH_LIMIT: usize = 3;

/// 内置目录（official / peri-market）服务端要求搜索至少 3 个字符。
fn source_requires_min_query(alias: &str) -> bool {
    alias == peri_config::OFFICIAL_MCP_REGISTRY_ALIAS
        || alias == peri_config::PERI_MARKET_REGISTRY_ALIAS
}

fn map_error(error: RegistryClientError) -> MarketFetchStatus {
    match error {
        RegistryClientError::RateLimited { retry_after, .. } => MarketFetchStatus::RateLimited {
            retry_after: retry_after.map(|d| format!("{}s", d.as_secs())),
        },
        RegistryClientError::Timeout
        | RegistryClientError::Tls(_)
        | RegistryClientError::Transport(_) => MarketFetchStatus::Offline(error.to_string()),
        other => MarketFetchStatus::Error(other.to_string()),
    }
}

fn installed_pairs() -> Vec<(String, String, String)> {
    MCP_SERVERS
        .state()
        .read()
        .iter()
        .filter_map(|server| {
            let registry = server.registry.as_ref()?;
            Some((
                server.name.clone(),
                registry.name.clone(),
                registry.registry.clone(),
            ))
        })
        .collect()
}

pub(crate) fn dispatch_browse(market: State<MarketState>) {
    let scope = current_scope();
    let mut guard = market.write();
    guard.ensure_sources();
    let query = guard.editor.text.trim().to_string();
    if !query.is_empty()
        && query.chars().count() < SHORT_SEARCH_LIMIT
        && source_requires_min_query(&guard.source_alias)
    {
        guard.status = MarketFetchStatus::Error(i18n::tr("panel-mcp-market-search-too-short"));
        return;
    }
    guard.query = query.clone();
    let url = guard.source_url.clone();
    let Some(ticket) = guard.begin_fetch(scope) else {
        return;
    };
    drop(guard);
    tokio::spawn(async move {
        let result = browse_once(&url, &query).await;
        let Some(mut state) = market.try_write() else {
            return;
        };
        if ticket.scope() != &current_scope() {
            return;
        }
        let mapped = result.map(|(mut items, next)| {
            MarketState::mark_installed(&mut items, &installed_pairs());
            (items, next)
        });
        state.complete_list(&ticket, mapped, false);
    });
}

async fn browse_once(
    url: &str,
    query: &str,
) -> Result<(Vec<MarketListItem>, Option<String>), MarketFetchStatus> {
    let client = RegistryClient::new(url).map_err(map_error)?;
    let list = if query.is_empty() {
        client.list_latest(None).await
    } else {
        client.search(query, None).await
    }
    .map_err(map_error)?;
    let items = list
        .response
        .servers
        .iter()
        .map(MarketState::from_list_item)
        .collect();
    Ok((items, list.response.metadata.next_cursor.clone()))
}

pub(crate) fn dispatch_next_page(market: State<MarketState>) {
    let scope = current_scope();
    let mut guard = market.write();
    let Some(cursor) = guard.next_cursor.clone() else {
        return;
    };
    if matches!(guard.status, MarketFetchStatus::RateLimited { .. }) {
        return;
    }
    let url = guard.source_url.clone();
    let query = guard.query.clone();
    let Some(ticket) = guard.begin_fetch(scope) else {
        return;
    };
    drop(guard);
    tokio::spawn(async move {
        let result = next_page_once(&url, &query, &cursor).await;
        let Some(mut state) = market.try_write() else {
            return;
        };
        if ticket.scope() != &current_scope() {
            return;
        }
        let mapped = result.map(|(mut items, next)| {
            MarketState::mark_installed(&mut items, &installed_pairs());
            (items, next)
        });
        state.complete_list(&ticket, mapped, true);
    });
}

async fn next_page_once(
    url: &str,
    query: &str,
    cursor: &str,
) -> Result<(Vec<MarketListItem>, Option<String>), MarketFetchStatus> {
    let client = RegistryClient::new(url).map_err(map_error)?;
    let search = if query.is_empty() { None } else { Some(query) };
    let list = client
        .next_page(search, None, cursor)
        .await
        .map_err(map_error)?;
    let items = list
        .response
        .servers
        .iter()
        .map(MarketState::from_list_item)
        .collect();
    Ok((items, list.response.metadata.next_cursor.clone()))
}

pub(crate) fn dispatch_detail(market: State<MarketState>, name: String, version: String) {
    let scope = current_scope();
    let mut guard = market.write();
    let url = guard.source_url.clone();
    let Some(ticket) = guard.begin_fetch(scope) else {
        return;
    };
    drop(guard);
    tokio::spawn(async move {
        let result = detail_once(&url, &name, &version).await;
        let Some(mut state) = market.try_write() else {
            return;
        };
        if !ticket_is_current(&ticket) {
            return;
        }
        if !state.finish_loading(&ticket) {
            return;
        }
        match result {
            Ok(detail) => state.open_detail(detail),
            Err(status) => {
                state.status = status;
            }
        }
    });
}

async fn detail_once(
    url: &str,
    name: &str,
    version: &str,
) -> Result<MarketDetail, MarketFetchStatus> {
    let client = RegistryClient::new(url).map_err(map_error)?;
    let response = client
        .exact_detail(name, version)
        .await
        .map_err(map_error)?
        .response;
    let plan = convert_server_detail(&response, url).map_err(|error| error.to_string());
    let lifecycle = match &plan {
        Ok(plan) => Some(plan.lifecycle.clone()),
        Err(_) => None,
    };
    let not_installable = match &plan {
        Err(message) => Some(message.clone()),
        Ok(plan) if plan.lifecycle.blocks_install() => {
            Some(i18n::tr("panel-mcp-market-not-installable-deleted"))
        }
        Ok(_) => None,
    };
    let already_installed_as = installed_pairs()
        .into_iter()
        .find(|(_, registry_name, registry_url)| registry_name == name && registry_url == url)
        .map(|(local, _, _)| local);
    let local_name = plan
        .as_ref()
        .map(|plan| plan.suggested_instance_name.clone())
        .unwrap_or_else(|_| peri_middlewares::mcp::suggested_instance_name(name));
    let status = lifecycle
        .as_ref()
        .map(MarketState::lifecycle_label)
        .or_else(|| {
            response
                .meta
                .as_ref()
                .and_then(|meta| meta.get("io.modelcontextprotocol.registry/official"))
                .and_then(|official| official.get("status"))
                .and_then(|value| value.as_str())
                .map(str::to_string)
        });
    let _ = lifecycle.map(|l: RegistryLifecycleStatus| l);
    Ok(MarketDetail {
        name: response.server.name.clone(),
        version: response.server.version.clone(),
        description: response.server.description.clone(),
        status,
        detail: response,
        plan,
        not_installable,
        already_installed_as,
        local_name,
        action: 0,
    })
}

pub(crate) fn dispatch_install(market: State<MarketState>) {
    let scope = current_scope();
    let mut guard = market.write();
    if guard.submitting {
        return;
    }
    let Some(detail) = guard.detail.clone() else {
        return;
    };
    if detail.not_installable.is_some() || detail.plan.is_err() {
        guard.feedback = Some(i18n::tr("panel-mcp-market-not-installable"));
        return;
    }
    if detail.already_installed_as.is_some() {
        guard.feedback = Some(i18n::tr("panel-mcp-market-already-installed"));
        return;
    }
    let Ok(plan) = detail.plan.clone() else {
        return;
    };
    let local_name = detail.local_name.clone();
    if let Err(message) = preflight_market_install(&local_name) {
        guard.feedback = Some(message);
        return;
    }
    guard.submitting = true;
    guard.feedback = None;
    drop(guard);

    tokio::spawn(async move {
        let persist = persist_install(&local_name, plan.config.clone());
        let apply = match &persist {
            Ok(()) => {
                // 与 CLI 一致：落盘后再读合并视图。同名项目级条目仍优先时置 true，
                // reconcile 不得停掉项目管理的 live 实例。
                let project_shadowed = existing_server_source(&local_name)
                    .is_some_and(|source| matches!(source, ConfigSource::Project(_)));
                reconcile_upsert(&local_name, plan.config, project_shadowed).await
            }
            Err(_) => Ok(()),
        };
        let Some(mut state) = market.try_write() else {
            return;
        };
        if scope != current_scope() {
            return;
        }
        state.submitting = false;
        match (persist, apply) {
            (Ok(()), Ok(())) => {
                state.feedback = Some(i18n::tr("panel-mcp-market-install-saved"));
                state.close_detail();
                // 回到列表后刷新标记。
                MarketState::mark_installed(&mut state.items, &installed_pairs());
            }
            (Ok(()), Err(message)) => {
                state.feedback = Some(i18n::tr_args(
                    "panel-mcp-market-saved-apply-failed",
                    &[("detail".into(), message.into())],
                ));
            }
            (Err(message), _)
                if message.contains("already exists") || message.contains("Conflict") =>
            {
                state.feedback = Some(i18n::tr_args(
                    "panel-mcp-market-conflict",
                    &[("detail".into(), message.into())],
                ));
            }
            (Err(message), _) => {
                state.feedback = Some(i18n::tr_args(
                    "panel-mcp-market-install-failed",
                    &[("detail".into(), message.into())],
                ));
            }
        }
    });
}

/// 安装前闸门：字符集 / 保留名 / 配置与 live 池冲突（对齐 CLI `validate_local_name`）。
fn preflight_market_install(name: &str) -> Result<(), String> {
    validate_global_mcp_instance_name(name).map_err(|error| error.to_string())?;
    if let Some(source) = existing_server_source(name) {
        let scope = match source {
            ConfigSource::Global(_) => "global",
            ConfigSource::Project(_) => "project",
            ConfigSource::Plugin => "plugin",
            ConfigSource::Builtin { .. } => "builtin",
            ConfigSource::Acp => "acp",
            ConfigSource::WorkspaceRemote => "remote",
        };
        return Err(i18n::tr_args(
            "panel-mcp-market-conflict",
            &[(
                "detail".into(),
                format!("local name `{name}` already exists (scope={scope})").into(),
            )],
        ));
    }
    if MCP_SERVERS
        .state()
        .read()
        .iter()
        .any(|server| server.name == name)
    {
        return Err(i18n::tr_args(
            "panel-mcp-market-conflict",
            &[(
                "detail".into(),
                format!("local name `{name}` already exists in live MCP pool").into(),
            )],
        ));
    }
    Ok(())
}

fn existing_server_source(name: &str) -> Option<ConfigSource> {
    let handle = crate::kit::atoms::CONFIG_SOURCE_HANDLE.get()?;
    let snapshot = handle.snapshot()?;
    snapshot
        .mcp()
        .mcp_servers
        .get(name)
        .and_then(|config| config.source.clone())
}

fn persist_install(
    name: &str,
    config: peri_acp_types::plugin::McpServerConfig,
) -> Result<(), String> {
    // 落盘层再次校验保留名；Market 不得依赖 UI 闸门单独守住。
    validate_global_mcp_instance_name(name).map_err(|error| error.to_string())?;
    let source = crate::kit::atoms::CONFIG_SOURCE_HANDLE
        .get()
        .ok_or_else(|| i18n::tr("panel-mcp-market-config-unavailable"))?;
    let revision = source
        .snapshot()
        .map(|snapshot| snapshot.revision())
        .ok_or_else(|| i18n::tr("panel-mcp-market-config-unavailable"))?;
    let change = GlobalMcpServerChange::Install {
        name: name.to_string(),
        config,
    };
    source
        .apply_global_mcp_server(revision, &change)
        .map(|_| ())
        .map_err(|error| error.to_string())
}

async fn reconcile_upsert(
    name: &str,
    config: peri_acp_types::plugin::McpServerConfig,
    project_shadowed: bool,
) -> Result<(), String> {
    let client = ACP_CLIENT_HANDLE
        .get()
        .cloned()
        .filter(|client| client.supports_mcp_control())
        .ok_or_else(|| i18n::tr("panel-mcp-control-unavailable"))?;
    let identity = client
        .stable_session_identity()
        .ok_or_else(|| i18n::tr("panel-mcp-oauth-start-no-session"))?;
    let operation_id = Uuid::now_v7().to_string();
    let params = json!({
        "action": "reconcile",
        "sessionId": identity.0,
        "serverName": name,
        "operationId": operation_id,
        "target": {
            "kind": "upsert",
            "config": config,
            "projectShadowed": project_shadowed,
        }
    });
    let response = client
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
    if response.get("action").and_then(|v| v.as_str()) != Some("reconcile") {
        return Err(i18n::tr("panel-mcp-control-unknown"));
    }
    Ok(())
}

fn ticket_is_current(ticket: &OperationTicket) -> bool {
    !ticket.is_cancelled() && ticket.scope() == &current_scope()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_sources_require_min_query() {
        assert!(source_requires_min_query(
            peri_config::OFFICIAL_MCP_REGISTRY_ALIAS
        ));
        assert!(source_requires_min_query(
            peri_config::PERI_MARKET_REGISTRY_ALIAS
        ));
        assert!(!source_requires_min_query("team"));
        assert!(!source_requires_min_query(""));
    }
}
